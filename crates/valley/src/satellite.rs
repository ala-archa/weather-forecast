//! Loads classification maps of Sentinel-2 L2A from the open catalog Earth Search.
//!
//! They only describe the snow on the ground for diagnostics, no forecast uses them.

#[cfg(test)]
mod tests;
pub mod viirs;

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::Value;
use thiserror::Error;
use url::Url;

use ala::core::{Areas, ClassError, ClassMap, Ground, GroundState};
use ala::domain::{Origin, UtcInstant, UtcSecond};
use ala::geo::{Bounds, CELLS, Frame, Grid, Zone};
use ala::ingest::ViirsError;
use ala::store::{
    Admission, Channel, KnownScene, Purpose, Scene, SceneError, Scenes, SnapshotStore, StoreError,
    TrafficError,
};

use crate::download::{Answer, Ask, Downloader, Failed, Part, Provider};
use crate::geodata::{GeoError, SceneFile};
use crate::nwp::Now;

pub const SOURCE: &str = "sentinel2";
pub const SEARCH: &str = "https://earth-search.aws.element84.com/v1/search";
/// The catalog may not send us to any other place.
pub const FILES: &str = "https://sentinel-cogs.s3.us-west-2.amazonaws.com/";
/// Version of everything that makes the kept bytes from the received ones.
const PARSER: &str = "scl-1";
/// Its codes are checked, another one may give them another meaning.
const BASELINE: &str = "05.";

/// Parts of a degree that the search is asked with, about ten metres.
const SEARCH_STEPS: f64 = 1e4;
/// About half a year of pictures.
const MAX_ITEMS: u32 = 80;
/// An item has about 20 kB.
const ANSWER_MAX_BYTES: u64 = 4_000_000;
/// The description of a real file takes about 4 kB.
const HEAD_BYTES: u64 = 8192;
const FILE_MAX_BYTES: u64 = 40_000_000;
/// A block has 512 by 512 pixels before it is packed.
const BLOCK_MAX_BYTES: u64 = 400_000;
const IN_FLIGHT: usize = 1;
const STARTS_PER_SECOND: u32 = if cfg!(test) { 1000 } else { 2 };

#[derive(Debug, Error)]
pub enum LoadError {
    #[error("the time is not known")]
    Clock,
    #[error("{url}: {source}")]
    Download { url: String, source: Box<Failed> },
    #[error("answer of the catalog: {0}")]
    Answer(#[from] serde_json::Error),
    #[error("the catalog has {0} pictures, at most {MAX_ITEMS} are loaded at once")]
    TooMany(u64),
    #[error("the catalog has {matched} pictures and gives {given}")]
    Incomplete { matched: u64, given: usize },
    #[error("archive of the granules: {0}")]
    Listing(&'static str),
    #[error(transparent)]
    Granule(#[from] ViirsError),
    #[error("the file is not in the known archive")]
    Place,
    #[error("the strip of the flight is not named")]
    Strip,
    #[error("size of the file is not usable")]
    Size,
    #[error("the file has no version, its parts may not belong together")]
    Version,
    #[error(transparent)]
    File(#[from] GeoError),
    #[error("kept pixels: {0}")]
    Pixels(#[from] ClassError),
    #[error(transparent)]
    Scene(#[from] SceneError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Traffic(#[from] TrafficError),
}

#[derive(Deserialize)]
struct Found {
    #[serde(rename = "numberMatched")]
    matched: u64,
    features: Vec<Value>,
}

#[derive(Deserialize)]
struct Item {
    id: String,
    properties: Properties,
    assets: Assets,
}

#[derive(Deserialize)]
struct Properties {
    datetime: UtcInstant,
    updated: UtcInstant,
    platform: String,
    #[serde(rename = "grid:code")]
    tile: String,
    #[serde(rename = "s2:datatake_id")]
    datatake: String,
    #[serde(rename = "s2:datastrip_id")]
    strip: String,
    #[serde(rename = "s2:generation_time")]
    generated: UtcInstant,
    #[serde(rename = "s2:processing_baseline")]
    baseline: String,
}

#[derive(Deserialize)]
struct Assets {
    scl: Asset,
}

#[derive(Deserialize)]
struct Asset {
    href: String,
}

impl Item {
    /// The identifier ends with the version of the processing: `GS2B_…_051025_N05.13`.
    fn datatake(&self) -> &str {
        let name = self.properties.datatake.as_str();
        name.rsplit_once("_N").map_or(name, |(flight, _)| flight)
    }

    /// Start of the sensing out of `…_20260926T091209_S20260926T054637_N05.13`. The time
    /// before it is that of the processing, every version has another one.
    fn strip(&self) -> Option<&str> {
        let (name, _) = self.properties.strip.rsplit_once("_N")?;
        let (_, start) = name.rsplit_once("_S")?;
        let is_time = !start.is_empty() && start.bytes().all(|one| one.is_ascii_alphanumeric());
        is_time.then_some(start)
    }
}

/// What a file has given.
#[derive(Default)]
struct Pixels {
    frame: Frame,
    codes: Vec<u8>,
    etag: Option<String>,
    rejection: Option<String>,
}

impl Pixels {
    fn rejected(reason: String) -> Self {
        Self {
            rejection: Some(reason),
            ..Self::default()
        }
    }
}

#[derive(Debug, Default)]
pub struct Report {
    pub new: usize,
    pub known: usize,
    /// New ones that must not be used.
    pub rejected: usize,
    /// Pictures that are not here, with the reasons.
    pub failures: Vec<(String, String)>,
    /// Pictures that the source may do without, so they are not missed.
    pub absent: Vec<String>,
}

pub struct Loader {
    downloader: Arc<Downloader>,
    provider: Provider,
    search: Url,
    files: Url,
    grid: Grid,
    store: SnapshotStore,
    scenes: Scenes,
    now: Now,
}

impl Loader {
    pub fn new(
        downloader: Arc<Downloader>,
        (search, files): (Url, Url),
        grid: Grid,
        store: SnapshotStore,
        scenes: Scenes,
        now: Now,
    ) -> Self {
        Self {
            downloader,
            provider: Provider::new(SOURCE, Channel::Other, IN_FLIGHT, STARTS_PER_SECOND),
            search,
            files,
            grid,
            store,
            scenes,
            now,
        }
    }

    /// Loads the pictures taken from a time on, one after another. One that fails does
    /// not stop the others.
    pub async fn load(&mut self, since: UtcSecond) -> Result<Report, LoadError> {
        let items = self.search(since).await?;
        let known = self.scenes.loaded(since)?;
        let mut report = Report::default();
        for item in items {
            let name = item["id"].as_str().unwrap_or("a picture").to_owned();
            let loaded = match serde_json::from_value::<Item>(item) {
                Ok(item) if known.iter().any(|scene| self.is_same(scene, &item)) => {
                    report.known += 1;
                    continue;
                }
                Ok(item) => self.receive(&item).await,
                Err(error) => Err(error.into()),
            };
            match loaded {
                Ok((Admission::New(_), is_rejected)) => {
                    report.new += 1;
                    report.rejected += usize::from(is_rejected);
                }
                Ok(_) => report.known += 1,
                Err(error) => report.failures.push((name, error.to_string())),
            }
        }
        Ok(report)
    }

    fn is_same(&self, scene: &Scene, item: &Item) -> bool {
        scene.id == item.id
            && scene.updated_at == item.properties.updated
            && scene.parser == self.parser()
            && scene.strip.as_deref() == item.strip()
    }

    /// The kept pixels are those of one area.
    fn parser(&self) -> String {
        let (west, north) = (self.grid.west(), self.grid.north());
        format!("{PARSER}:{west}:{north}{}", self.zone_mark())
    }

    /// Ends the name of the parser, the first zone has none.
    fn zone_mark(&self) -> String {
        match self.grid.zone() {
            Zone::DEFAULT => String::new(),
            zone => format!(":{zone}"),
        }
    }

    /// In another zone the same metres are another place.
    fn is_in_zone(&self, scene: &Scene) -> bool {
        let mark = scene.parser.find(":EPSG:");
        mark.map_or("", |at| &scene.parser[at..]) == self.zone_mark()
    }

    fn now(&self) -> Result<UtcInstant, LoadError> {
        (self.now)().ok_or(LoadError::Clock)
    }

    async fn search(&self, since: UtcSecond) -> Result<Vec<Value>, LoadError> {
        let bounds = self.grid.bounds().map_err(|_| LoadError::Place)?;
        let url = request(&self.search, bounds, since);
        let answer = self.get(&url, None, None, ANSWER_MAX_BYTES).await?;
        let found: Found = serde_json::from_slice(&answer.body)?;
        if found.matched > u64::from(MAX_ITEMS) {
            return Err(LoadError::TooMany(found.matched));
        }
        // A picture that is silently absent would look like one that does not exist.
        if found.features.len() as u64 != found.matched {
            return Err(LoadError::Incomplete {
                matched: found.matched,
                given: found.features.len(),
            });
        }
        Ok(found.features)
    }

    async fn get(
        &self,
        url: &Url,
        part: Option<Part>,
        version: Option<String>,
        limit: u64,
    ) -> Result<Answer, LoadError> {
        let ask = Ask {
            url: url.clone(),
            part,
            version,
            limit,
            purpose: Purpose::Data,
        };
        let answer = self.downloader.get(&self.provider, &ask).await;
        answer.map_err(|failed| LoadError::Download {
            url: url.to_string(),
            source: Box::new(failed),
        })
    }

    /// Returns also whether the picture must not be used.
    async fn receive(&mut self, item: &Item) -> Result<(Admission, bool), LoadError> {
        let first_seen = self.now()?;
        let strip = item.strip().ok_or(LoadError::Strip)?.to_owned();
        let mut pixels = match self.pixels(item).await {
            // The file is what it is, loading it again would not help.
            Err(LoadError::File(error @ GeoError::Wrong { .. })) => {
                Pixels::rejected(error.to_string())
            }
            other => other?,
        };
        // Small corrections of the clock must not reorder the arrival.
        let received_at = self.now()?.max(first_seen);
        if let Err(error) = ClassMap::new(pixels.frame, pixels.codes.clone()) {
            pixels.rejection = Some(error.to_string());
        }
        // The bytes come first, the journal may refer only to what is there.
        let sha256 = self.store.put_object(&pixels.codes)?;
        let properties = &item.properties;
        let scene = Scene {
            tile: properties.tile.clone(),
            datatake: item.datatake().to_owned(),
            strip: Some(strip),
            id: item.id.clone(),
            platform: properties.platform.clone(),
            baseline: properties.baseline.clone(),
            acquired_at: properties.datetime,
            generated_at: properties.generated,
            updated_at: properties.updated,
            uri: item.assets.scl.href.clone(),
            etag: pixels.etag,
            frame: pixels.frame,
            parser: self.parser(),
            first_seen,
            received_at,
            decoded_at: self.now()?.max(received_at),
            sha256,
            rejection: pixels.rejection,
        };
        let now = || (self.now)().map(|now| now.max(scene.decoded_at));
        let admission = self.scenes.admit(Origin::Live, &scene, now)?;
        Ok((admission, scene.rejection.is_some()))
    }

    /// Asks for the description of the file and then only for the blocks of the area.
    async fn pixels(&self, item: &Item) -> Result<Pixels, LoadError> {
        let baseline = &item.properties.baseline;
        if !baseline.starts_with(BASELINE) {
            return Ok(Pixels::rejected(format!(
                "processing {baseline} is not known"
            )));
        }
        let url = Url::parse(&item.assets.scl.href).map_err(|_| LoadError::Place)?;
        if url.origin() != self.files.origin() {
            return Err(LoadError::Place);
        }
        let head = Part {
            first: 0,
            last: HEAD_BYTES - 1,
        };
        let head = self.get(&url, Some(head), None, HEAD_BYTES).await?;
        let size = head.object_bytes.filter(|size| *size <= FILE_MAX_BYTES);
        let size = size.ok_or(LoadError::Size)? as usize;
        if head.version.is_none() {
            return Err(LoadError::Version);
        }
        let mut file = SceneFile::new(url.as_str(), &head.body, size);
        for part in file.parts(self.grid)? {
            let (first, last) = part.into_inner();
            let part = Some(Part { first, last });
            let version = head.version.clone();
            let answer = self.get(&url, part, version, BLOCK_MAX_BYTES).await?;
            file.put(first, &answer.body);
        }
        let (frame, codes) = file.cut(self.grid)?;
        Ok(Pixels {
            frame,
            codes,
            etag: head.version,
            rejection: None,
        })
    }

    /// Areas of the classes in every cell. Absent for a picture that must not be used.
    fn areas(&self, scene: &Scene) -> Result<Option<Vec<Areas>>, LoadError> {
        if scene.rejection.is_some() {
            return Ok(None);
        }
        let map = ClassMap::new(scene.frame, self.store.object(scene.sha256)?)?;
        Ok(Some(map.areas(self.grid)))
    }

    /// Lines about the pictures taken from a time on and about what they show together.
    pub fn describe(&self, since: UtcSecond) -> Result<Vec<String>, LoadError> {
        let now = self.now()?;
        let mut ground = Ground::default();
        let mut lines = Vec::new();
        for KnownScene { scene, .. } in self.scenes.latest(since)? {
            if !self.is_in_zone(&scene) {
                continue;
            }
            let name = format!("{} {}", scene.acquired_at, scene.platform);
            let Some(cells) = self.areas(&scene)? else {
                let reason = scene.rejection.unwrap_or_default();
                lines.push(format!("{name}: not used, {reason}"));
                continue;
            };
            lines.push(format!("{name}: {}", describe(&cells.iter().sum())));
            ground.add(scene.acquired_at, cells);
        }
        let mut states: BTreeMap<GroundState, usize> = BTreeMap::new();
        let mut ages: Option<(f64, f64)> = None;
        for seen in ground.usable().iter().flatten() {
            *states.entry(seen.areas.state()).or_default() += 1;
            let age = seen.age_h(now);
            let (least, most) = ages.unwrap_or((age, age));
            ages = Some((least.min(age), most.max(age)));
        }
        let count = |state| states.get(&state).copied().unwrap_or(0);
        let seen: usize = states.values().sum();
        lines.push(match ages {
            None => "no cell has shown its land".to_owned(),
            Some((least, most)) => format!(
                "last sight of land: {seen} of {CELLS} cells, {least:.0} to {most:.0} h ago, \
                 snow or ice in {}, bare {}, water {}, mostly hidden {}",
                count(GroundState::SnowOrIce),
                count(GroundState::Bare),
                count(GroundState::Water),
                count(GroundState::Unknown),
            ),
        });
        Ok(lines)
    }

    /// Bytes that all sources have cost in the last 24 hours.
    pub fn spent(&self) -> Result<u64, LoadError> {
        Ok(self.downloader.traffic().usage(self.now()?)?.all.spent)
    }
}

/// West, south, east and north, rounded outwards.
fn bbox(bounds: Bounds) -> String {
    let down = |degrees: f64| (degrees * SEARCH_STEPS).floor() / SEARCH_STEPS;
    let up = |degrees: f64| (degrees * SEARCH_STEPS).ceil() / SEARCH_STEPS;
    let Bounds {
        west,
        south,
        east,
        north,
    } = bounds;
    format!(
        "{:.4},{:.4},{:.4},{:.4}",
        down(west),
        down(south),
        up(east),
        up(north)
    )
}

fn request(search: &Url, bounds: Bounds, since: UtcSecond) -> Url {
    let mut url = search.clone();
    url.query_pairs_mut()
        .append_pair("collections", "sentinel-2-l2a")
        .append_pair("bbox", &bbox(bounds))
        .append_pair("datetime", &format!("{since}/.."))
        .append_pair("limit", &MAX_ITEMS.to_string());
    url
}

fn describe(areas: &Areas) -> String {
    let percent = |part: u32| 100.0 * f64::from(part) / f64::from(areas.total());
    let snow = match areas.snow_ice_fraction() {
        Some(share) => format!("{:.2} % of it snow or ice", 100.0 * share),
        None => "snow is not known".to_owned(),
    };
    let [_, _, dark, shadow, .., probable, high, cirrus, _] = areas.classes;
    format!(
        "land seen on {:.2} %, {snow}, clouds {:.2} %, shadow {:.2} %, not covered {:.2} %",
        100.0 * areas.coverage(),
        percent(probable + high + cirrus),
        percent(dark + shadow),
        percent(areas.uncovered),
    )
}
