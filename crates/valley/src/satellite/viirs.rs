//! Loads clouds and snow of VIIRS from the open archive of NOAA.
//!
//! The catalog of NASA tells when the satellites were above the hut, the smallest product
//! then tells which of the granules has the area. They only describe the sky for
//! diagnostics, no forecast uses them.

#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::sync::Arc;

use serde::Deserialize;
use url::Url;

use ala::domain::{Origin, UtcInstant, UtcSecond};
use ala::geo::{Grid, LonLat, PIXEL_M, SIDE, Utm43};
use ala::ingest::{Area, GranuleName, Product, Satellite, Sight, Window};
use ala::store::{Admission, Channel, Granule, Purpose, Scenes, SnapshotStore};

use super::{LoadError, Report};
use crate::download::{Answer, Ask, Downloader, Provider};
use crate::geodata::read_granule;
use crate::nwp::Now;

pub const SOURCE: &str = "viirs";
pub const PASSES: &str = "https://cmr.earthdata.nasa.gov/search/granules.json";
const PARSER: &str = "viirs-1";
/// It has 8 MB, the others up to 70.
const PROBE: Product = Product::CloudPhase;

/// About half a month of one satellite.
const MAX_PASSES: usize = 100;
const ANSWER_MAX_BYTES: u64 = 4_000_000;
const FILE_MAX_BYTES: u64 = 120_000_000;
/// A granule that began so long before a pass may still belong to it.
const GRANULE_S: i64 = 90;
const HOUR_S: i64 = 3600;
const IN_FLIGHT: usize = 1;
const STARTS_PER_SECOND: u32 = if cfg!(test) { 1000 } else { 2 };

/// Archives of the satellites, in the order of `Satellite::ALL`.
pub const ARCHIVES: [&str; 2] = [
    "https://noaa-nesdis-n20-pds.s3.amazonaws.com/",
    "https://noaa-nesdis-n21-pds.s3.amazonaws.com/",
];

fn collection(satellite: Satellite) -> &'static str {
    match satellite {
        Satellite::Noaa20 => "VJ102IMG_NRT",
        Satellite::Noaa21 => "VJ202IMG_NRT",
    }
}

#[derive(Deserialize)]
struct Passes {
    feed: Feed,
}

#[derive(Deserialize)]
struct Feed {
    entry: Vec<Pass>,
}

/// Six minutes of the flight, the hut is somewhere below them.
#[derive(Deserialize)]
struct Pass {
    time_start: UtcInstant,
    time_end: UtcInstant,
}

/// File that the archive has.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Listed {
    name: GranuleName,
    key: String,
    updated_at: UtcInstant,
    etag: String,
    size: u64,
}

pub struct Loader {
    downloader: Arc<Downloader>,
    passes: Url,
    archives: [Url; 2],
    nasa: Provider,
    noaa: Provider,
    area: Area,
    hut: LonLat,
    store: SnapshotStore,
    granules: Scenes<Granule>,
    now: Now,
}

impl Loader {
    pub fn new(
        downloader: Arc<Downloader>,
        (passes, archives): (Url, [Url; 2]),
        (grid, hut): (Grid, LonLat),
        (store, granules): (SnapshotStore, Scenes<Granule>),
        now: Now,
    ) -> Result<Self, LoadError> {
        let provider = |name| Provider::new(name, Channel::Other, IN_FLIGHT, STARTS_PER_SECOND);
        Ok(Self {
            downloader,
            passes,
            archives,
            nasa: provider("cmr"),
            noaa: provider(SOURCE),
            area: area(grid)?,
            hut,
            store,
            granules,
            now,
        })
    }

    fn now(&self) -> Result<UtcInstant, LoadError> {
        (self.now)().ok_or(LoadError::Clock)
    }

    /// The kept pixels are those around one area.
    fn parser(&self) -> String {
        format!("{PARSER}:{:.4}:{:.4}", self.area.west, self.area.north)
    }

    /// Loads the granules above the hut from a time on. One that fails does not stop the
    /// others.
    pub async fn load(&mut self, since: UtcSecond) -> Result<Report, LoadError> {
        let mut report = Report::default();
        for (satellite, archive) in Satellite::ALL.into_iter().zip(self.archives.clone()) {
            for pass in self.passes(satellite, since).await? {
                let title = format!("{satellite} at {}", pass.time_start);
                if let Err(error) = self.pass(satellite, &archive, &pass, &mut report).await {
                    report.failures.push((title, error.to_string()));
                }
            }
        }
        Ok(report)
    }

    async fn passes(&self, satellite: Satellite, since: UtcSecond) -> Result<Vec<Pass>, LoadError> {
        let mut url = self.passes.clone();
        url.query_pairs_mut()
            .append_pair("short_name", collection(satellite))
            .append_pair("point", &format!("{},{}", self.hut.lon, self.hut.lat))
            .append_pair("temporal", &format!("{since},"))
            .append_pair("sort_key", "start_date")
            .append_pair("page_size", &MAX_PASSES.to_string());
        let answer = self.get(&self.nasa, &url, None, ANSWER_MAX_BYTES).await?;
        let found: Passes = serde_json::from_slice(&answer.body)?;
        let entries = found.feed.entry;
        // More of them may be there, they would be absent without a word.
        if entries.len() >= MAX_PASSES {
            return Err(LoadError::Listing("too many passes for one time"));
        }
        Ok(entries)
    }

    async fn pass(
        &mut self,
        satellite: Satellite,
        archive: &Url,
        pass: &Pass,
        report: &mut Report,
    ) -> Result<(), LoadError> {
        let early = pass.time_start.second().checked_add(-GRANULE_S);
        let early = early.map_err(|_| LoadError::Clock)?;
        let mut candidates = Vec::new();
        let hours: BTreeSet<i64> = [early, pass.time_end.second()]
            .map(|time| time.unix().div_euclid(HOUR_S))
            .into();
        for hour in hours {
            let hour = UtcSecond::from_unix(hour * HOUR_S).map_err(|_| LoadError::Clock)?;
            let digits: String = stamp(hour).chars().take(10).collect();
            candidates.extend(self.list(archive, PROBE, satellite, hour, &digits).await?);
        }
        candidates.retain(|one| one.name.end > pass.time_start && one.name.start < pass.time_end);
        if candidates.is_empty() {
            return Err(LoadError::Listing("no granules of the pass are there yet"));
        }
        for probe in candidates {
            let start = probe.name.start;
            if !self.keep(archive, &probe, report).await? {
                continue;
            }
            for product in Product::ALL.into_iter().filter(|one| *one != PROBE) {
                let title = format!("{satellite} {product} at {start}");
                let listed = self
                    .list(archive, product, satellite, start.second(), &stamp(start))
                    .await?;
                let same = listed.iter().find(|one| one.name.start == start);
                let done = match same {
                    Some(listed) => self.keep(archive, listed, report).await.map(|_| ()),
                    // It needs the light of the day.
                    None if product == Product::SnowCover => {
                        report.absent.push(title);
                        continue;
                    }
                    None => Err(LoadError::Listing("it is not there yet")),
                };
                if let Err(error) = done {
                    report.failures.push((title, error.to_string()));
                }
            }
        }
        Ok(())
    }

    /// Files whose scan starts with the given digits, only the last version of each.
    async fn list(
        &self,
        archive: &Url,
        product: Product,
        satellite: Satellite,
        day: UtcSecond,
        digits: &str,
    ) -> Result<Vec<Listed>, LoadError> {
        let day = stamp(day);
        let part = |from: usize, to: usize| day.get(from..to).unwrap_or_default();
        let date = format!("{}/{}/{}", part(0, 4), part(4, 6), part(6, 8));
        let start = GranuleName::beginning(product, satellite);
        let prefix = format!("{}/{date}/{start}_s{digits}", product.directory());
        let mut url = archive.clone();
        url.query_pairs_mut()
            .append_pair("list-type", "2")
            .append_pair("prefix", &prefix);
        let answer = self.get(&self.noaa, &url, None, ANSWER_MAX_BYTES).await?;
        let mut last: Vec<Listed> = Vec::new();
        for one in listed(&String::from_utf8_lossy(&answer.body))? {
            match last
                .iter_mut()
                .find(|other| other.name.start == one.name.start)
            {
                Some(other) if other.name.created <= one.name.created => *other = one,
                Some(_) => {}
                None => last.push(one),
            }
        }
        Ok(last)
    }

    /// Keeps the pixels around the area, unless they are here. Returns whether the granule
    /// has shown the area.
    async fn keep(
        &mut self,
        archive: &Url,
        listed: &Listed,
        report: &mut Report,
    ) -> Result<bool, LoadError> {
        let id = listed.key.rsplit('/').next().unwrap_or_default().to_owned();
        let known = self.granules.loaded(listed.name.start.second())?;
        let known = known
            .into_iter()
            .find(|one| one.id == id && one.etag == listed.etag && one.parser == self.parser());
        if let Some(known) = known {
            report.known += 1;
            return Ok(known.rejection.is_none());
        }
        let url = archive.join(&listed.key).map_err(|_| LoadError::Place)?;
        if listed.size == 0 || listed.size > FILE_MAX_BYTES {
            return Err(LoadError::Size);
        }
        let first_seen = self.now()?;
        let version = Some(listed.etag.clone());
        let answer = self.get(&self.noaa, &url, version, listed.size).await?;
        // A part of a file must not get to the reader.
        if answer.body.len() as u64 != listed.size {
            return Err(LoadError::Size);
        }
        if answer.version.as_ref() != Some(&listed.etag) {
            return Err(LoadError::Version);
        }
        let received_at = self.now()?.max(first_seen);
        let mut bytes = answer.body.to_vec();
        let read = read_granule(url.as_str(), &mut bytes, &listed.name, self.area);
        // To be beside the area is not a fault of the file.
        report.rejected += usize::from(read.is_err());
        let (window, rejection) = match read {
            Ok(Some(window)) => (serde_json::to_vec(&window)?, None),
            Ok(None) => (
                Vec::new(),
                Some("no pixel is inside of the area".to_owned()),
            ),
            // The file is what it is, loading it again would not help.
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        // The bytes come first, the journal may refer only to what is there.
        let sha256 = self.store.put_object(&window)?;
        let granule = Granule {
            platform: listed.name.satellite.to_string(),
            product: listed.name.product.to_string(),
            id,
            scan_start: listed.name.start,
            scan_end: listed.name.end,
            generated_at: listed.name.created,
            updated_at: listed.updated_at,
            uri: url.to_string(),
            etag: listed.etag.clone(),
            size: listed.size,
            parser: self.parser(),
            first_seen,
            received_at,
            decoded_at: self.now()?.max(received_at),
            sha256,
            rejection,
        };
        let now = || (self.now)().map(|now| now.max(granule.decoded_at));
        match self.granules.admit(Origin::Live, &granule, now)? {
            Admission::New(_) => report.new += 1,
            _ => report.known += 1,
        }
        Ok(granule.rejection.is_none())
    }

    async fn get(
        &self,
        provider: &Provider,
        url: &Url,
        version: Option<String>,
        limit: u64,
    ) -> Result<Answer, LoadError> {
        let ask = Ask {
            url: url.clone(),
            part: None,
            version,
            limit,
            purpose: Purpose::Data,
        };
        let answer = self.downloader.get(provider, &ask).await;
        answer.map_err(|failed| LoadError::Download {
            url: url.to_string(),
            source: Box::new(failed),
        })
    }
}

/// Around the whole grid, in degrees.
fn area(grid: Grid) -> Result<Area, LoadError> {
    let side = f64::from(SIDE * PIXEL_M);
    let (west, north) = (f64::from(grid.west()), f64::from(grid.north()));
    let mut found: Option<Area> = None;
    for (x, y) in [(0.0, 0.0), (side, 0.0), (0.0, side), (side, side)] {
        let corner = Utm43 {
            east: west + x,
            north: north - y,
        };
        let LonLat { lon, lat } = corner.try_into().map_err(|_| LoadError::Place)?;
        let one = found.unwrap_or(Area {
            west: lon,
            south: lat,
            east: lon,
            north: lat,
        });
        found = Some(Area {
            west: one.west.min(lon),
            south: one.south.min(lat),
            east: one.east.max(lon),
            north: one.north.max(lat),
        });
    }
    found.ok_or(LoadError::Place)
}

/// Time as the names of the files have it, `202612300728220`.
fn stamp(time: impl Into<UtcInstant>) -> String {
    let text = time.into().to_string();
    let (seconds, tenth) = text.split_once('.').unwrap_or((&text, "0"));
    let digits = seconds.chars().filter(char::is_ascii_digit);
    digits.chain(tenth.chars().take(1)).collect()
}

/// Reads the answer of the archive. Its keys and numbers never have marks of XML.
fn listed(text: &str) -> Result<Vec<Listed>, LoadError> {
    let wrong = || LoadError::Listing("the answer is not a list of files");
    if !text.contains("<ListBucketResult") {
        return Err(wrong());
    }
    if tag(text, "IsTruncated") != Some("false") {
        return Err(LoadError::Listing("the list is not complete"));
    }
    let mut found = Vec::new();
    for item in text.split("<Contents>").skip(1) {
        let key = tag(item, "Key").ok_or_else(wrong)?;
        let id = key.rsplit('/').next().unwrap_or_default();
        found.push(Listed {
            name: id.parse()?,
            key: key.to_owned(),
            updated_at: tag(item, "LastModified")
                .and_then(|time| time.parse().ok())
                .ok_or_else(wrong)?,
            etag: tag(item, "ETag").ok_or_else(wrong)?.replace("&quot;", "\""),
            size: tag(item, "Size")
                .and_then(|size| size.parse().ok())
                .ok_or_else(wrong)?,
        });
    }
    Ok(found)
}

fn tag<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let (_, rest) = text.split_once(&format!("<{name}>"))?;
    rest.split_once(&format!("</{name}>"))
        .map(|(value, _)| value)
}

impl Loader {
    /// Lines about what the granules from a time on have shown in the area.
    pub fn describe(&self, since: UtcSecond) -> Result<Vec<String>, LoadError> {
        let mut lines = Vec::new();
        for known in self.granules.latest(since)? {
            let one = known.scene;
            let title = format!("{} {} {}", one.scan_end, one.platform, one.product);
            if let Some(reason) = one.rejection {
                lines.push(format!("{title}: not used, {reason}"));
                continue;
            }
            let name: GranuleName = one.id.parse()?;
            let window: Window = serde_json::from_slice(&self.store.object(one.sha256)?)?;
            let sight = window.sight(name.product, self.area)?;
            lines.push(format!("{title}: {}", describe(name.product, &sight)));
        }
        if lines.is_empty() {
            lines.push("no granule has shown the area".to_owned());
        }
        Ok(lines)
    }

    /// Bytes that all sources have cost in the last 24 hours.
    pub fn spent(&self) -> Result<u64, LoadError> {
        Ok(self.downloader.traffic().usage(self.now()?)?.all.spent)
    }
}

fn describe(product: Product, sight: &Sight) -> String {
    let Sight { pixels, values, .. } = sight;
    let seen = format!("{} of {pixels} pixels have a value", values.len());
    let Some(least) = values.iter().copied().reduce(f64::min) else {
        return seen;
    };
    let most = values.iter().copied().fold(least, f64::max);
    let classes = |names: &[&str]| {
        let count = |class| {
            values
                .iter()
                .filter(|value| **value == class as f64)
                .count()
        };
        let counts = names.iter().enumerate();
        let counts = counts.map(|(class, name)| format!("{name} {}", count(class)));
        counts.collect::<Vec<_>>().join(", ")
    };
    let details = match product {
        Product::CloudMask => classes(&["clear", "probably clear", "probably cloudy", "cloudy"]),
        // Of the cloud, not of what falls out of it.
        Product::CloudPhase => {
            classes(&["clear", "water", "supercooled", "mixed", "ice", "unknown"])
        }
        Product::CloudHeight => format!(
            "tops from {least:.0} to {most:.0} m above the sea, {} pixels moved to the true place",
            sight.corrected
        ),
        // Above the sea and not above the slope.
        Product::CloudBase => format!("bases from {least:.0} to {most:.0} m above the sea"),
        Product::SnowCover => format!(
            "snow covers from {:.0} to {:.0} % of them",
            100.0 * least,
            100.0 * most
        ),
    };
    format!("{seen}, {details}")
}
