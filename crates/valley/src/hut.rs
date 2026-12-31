//! The forecast for the hut before any correction. It is kept only here for the later
//! comparison with the measurements, nothing that is published depends on it.

use std::error::Error;

use serde::Serialize;

use ala::config::{Algorithm, Loaded, ValleySettings};
use ala::core::{Absent, Blend, GustKind, Line, ModelRun, PointHour, Spot, Voice};
use ala::domain::{Family, Sha256Digest, UtcHour, UtcInstant};
use ala::geo::Fit;
use ala::ingest::{Models, RunOrigin, read_models};
use ala::store::{Admission, Catalog, ForecastKey, ForecastLog, FrozenHour, SnapshotStore};

/// Inputs of a forecast. The hours name the runs by their positions in it.
#[derive(Serialize)]
struct Details {
    format: &'static str,
    mode: String,
    lat: f64,
    lon: f64,
    /// Of the ground, the temperature belongs to 2 m above it.
    height_m: f64,
    families: Vec<Family>,
    max_init_age_h: u32,
    runs: Vec<RunDetails>,
    refused: Vec<String>,
}

#[derive(Serialize)]
struct RunDetails {
    source: String,
    run: String,
    access: ala::domain::Access,
    grid: String,
    geometry: String,
    /// Of the known revisions, the catalog gives them again for the same cutoff.
    revisions_sha256: String,
    fields: usize,
    unreadable: usize,
    ready_at: String,
    /// How the nodes are joined, absent when the place is too far from them.
    fit: Option<&'static str>,
    nodes: Vec<NodeDetails>,
}

#[derive(Serialize)]
struct NodeDetails {
    index: u32,
    lat: f64,
    lon: f64,
    surface_m: Option<f64>,
    weight: f64,
}

#[derive(Serialize)]
struct HourDetails {
    temperature: BlendDetails,
    pressure: BlendDetails,
    wind: BlendDetails,
    cloud: BlendDetails,
    /// Temperature, vapour and pressure of the same nodes.
    air: BlendDetails,
    humidity: Option<f64>,
    wet_bulb: [Option<f64>; 2],
    water: BlendDetails,
    gust: GustDetails,
    snowline: LineDetails,
    freezing: LineDetails,
    phase: i16,
}

#[derive(Serialize)]
struct BlendDetails {
    values: Option<Vec<f64>>,
    flags: i16,
    /// In the order of `gfs`, `icon`, `ifs`.
    voices: Vec<VoiceDetails>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum VoiceDetails {
    Present {
        run: usize,
        values: Vec<f64>,
        flags: i16,
        /// Indexes of those that have taken part.
        nodes: Vec<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        kind: Option<&'static str>,
    },
    Absent {
        missing: String,
    },
}

#[derive(Serialize)]
struct GustDetails {
    value: Option<f64>,
    kind: Option<&'static str>,
    flags: i16,
    voices: Vec<VoiceDetails>,
}

#[derive(Serialize)]
struct LineDetails {
    state: i16,
    height_m: Option<f64>,
    runs: [Option<usize>; 3],
}

/// Calculates the forecast of a closed cutoff and keeps it, unless it is here already.
/// Returns the number of its hours with a temperature.
pub fn freeze(
    config: &Loaded<ValleySettings>,
    (store, catalog): (&SnapshotStore, &Catalog),
    (cutoff, snapshot): (UtcHour, Sha256Digest),
    now: impl FnOnce() -> Option<UtcInstant>,
) -> Result<Option<usize>, Box<dyn Error>> {
    let (station, forecast) = (&config.project.station, &config.project.forecast);
    let mut log = ForecastLog::open(&config.node.root)?;
    let place = format!("{} {} {}", station.lat, station.lon, station.elevation_m);
    let key = ForecastKey {
        cutoff,
        site: station.id.clone(),
        site_version: Sha256Digest::of(place.as_bytes()),
        variant: Algorithm::Baseline1.id().to_owned(),
    };
    if log.has(&key)? {
        return Ok(None);
    }
    let clock = &config.project.clock;
    let count = clock.publish_hours + clock.reserve_hours;
    let models = read_models(
        catalog,
        store,
        &forecast.primary_families,
        forecast.max_init_age_h,
        (cutoff, count),
        &[station.location()],
    )?;
    let spot = models.inputs.spot(station.location(), station.elevation_m);
    let details = Details {
        format: "ala-point-1",
        mode: config.node.mode.to_string(),
        lat: station.lat,
        lon: station.lon,
        height_m: station.elevation_m,
        families: forecast.primary_families.clone(),
        max_init_age_h: forecast.max_init_age_h,
        runs: run_details(&models, &spot),
        refused: models.refused.clone(),
    };
    let writer = Writer {
        runs: &details.runs,
    };
    let hours = (0..count)
        .map(|number| {
            let hour = models.inputs.hour(number)?;
            writer.hour(&hour.at(&spot))
        })
        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    let known = hours.iter().filter(|hour| hour.temperature.is_ok()).count();
    let details = serde_json::to_string(&details)?;
    match log.freeze(&key, snapshot, (&details, &hours), now)? {
        Admission::New(_) => Ok(Some(known)),
        Admission::Repeated(_) => Ok(None),
        Admission::Conflict => Err("another forecast of the hour is already here".into()),
    }
}

fn run_details(models: &Models, spot: &Spot) -> Vec<RunDetails> {
    let of_run = |(run, origin): (&ModelRun, &RunOrigin)| {
        let stencil = spot.stencil(run.mesh);
        let nodes = stencil.iter().flat_map(|stencil| stencil.nodes());
        let nodes = nodes.filter_map(|(position, weight)| {
            let node = origin.geometry.nodes().get(position)?;
            Some(NodeDetails {
                index: node.index,
                lat: node.lat,
                lon: node.lon,
                surface_m: node.surface_m,
                weight,
            })
        });
        RunDetails {
            source: origin.series.source.to_string(),
            run: origin.start.to_string(),
            access: origin.series.access,
            grid: origin.series.grid.clone(),
            geometry: origin.series.geometry.to_string(),
            revisions_sha256: origin.revisions.to_string(),
            fields: origin.fields,
            unreadable: origin.unreadable,
            ready_at: origin.ready_at.to_string(),
            fit: stencil.map(|stencil| match stencil.fit {
                Fit::Bilinear => "bilinear",
                Fit::Triangle => "triangle",
                Fit::Nearest => "nearest",
            }),
            nodes: nodes.collect(),
        }
    };
    let runs = models.inputs.runs().iter();
    runs.zip(&models.origins).map(of_run).collect()
}

struct Writer<'a> {
    runs: &'a [RunDetails],
}

impl Writer<'_> {
    fn hour(&self, hour: &PointHour) -> Result<FrozenHour, Box<dyn Error>> {
        let details = HourDetails {
            temperature: self.blend(&hour.temperature),
            pressure: self.blend(&hour.pressure),
            wind: self.blend(&hour.wind),
            cloud: self.blend(&hour.cloud),
            air: self.blend(&hour.air),
            humidity: hour.humidity,
            wet_bulb: hour.wet_bulb,
            water: self.blend(&hour.water),
            gust: GustDetails {
                value: hour.gust.map(|gust| gust.speed.ms()),
                kind: hour.gust.map(|gust| name(gust.kind)),
                flags: hour.gust_flags.code(),
                voices: hour
                    .gust_voices
                    .iter()
                    .map(|one| {
                        let kind = one.ok().map(|one| name(one.kind));
                        self.voice(&one.map(|one| one.voice), kind)
                    })
                    .collect(),
            },
            snowline: line(&hour.snowline),
            freezing: line(&hour.freezing),
            phase: hour.phase.code(),
        };
        Ok(FrozenHour {
            start: hour.start.start(),
            temperature: match hour.temperature.values {
                Some([temperature]) => Ok(temperature),
                None => Err(reasons(&hour.temperature)),
            },
            details: serde_json::to_string(&details)?,
        })
    }

    fn blend<const N: usize>(&self, blend: &Blend<N>) -> BlendDetails {
        BlendDetails {
            values: blend.values.map(|values| values.to_vec()),
            flags: blend.flags.code(),
            voices: blend
                .voices
                .iter()
                .map(|one| self.voice(one, None))
                .collect(),
        }
    }

    fn voice<const N: usize>(
        &self,
        voice: &Result<Voice<N>, Absent>,
        kind: Option<&'static str>,
    ) -> VoiceDetails {
        match voice {
            Ok(voice) => {
                let nodes = self.runs.get(voice.run).map(|run| &run.nodes);
                let nodes = nodes.into_iter().flatten().enumerate();
                let used = nodes.filter(|(slot, _)| voice.nodes >> slot & 1 == 1);
                VoiceDetails::Present {
                    run: voice.run,
                    values: voice.values.to_vec(),
                    flags: voice.flags.code(),
                    nodes: used.map(|(_, node)| node.index).collect(),
                    kind,
                }
            }
            Err(reason) => VoiceDetails::Absent {
                missing: reason.to_string(),
            },
        }
    }
}

fn reasons<const N: usize>(blend: &Blend<N>) -> String {
    let reasons = ["gfs", "icon", "ifs"].iter().zip(&blend.voices);
    let reasons = reasons.filter_map(|(family, voice)| {
        let reason = voice.as_ref().err()?;
        Some(format!("{family}: {reason}"))
    });
    reasons.collect::<Vec<_>>().join("; ")
}

fn line(line: &Line) -> LineDetails {
    LineDetails {
        state: line.crossing.state().code(),
        height_m: line.crossing.height(),
        runs: line.runs,
    }
}

fn name(kind: GustKind) -> &'static str {
    match kind {
        GustKind::HourMaximum => "hour_maximum",
        GustKind::Proxy => "proxy",
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use ala::config::load_valley;
    use ala::domain::{
        Access, FieldKey, FieldRecord, Geometry, HeightCorrection, Interval, Level, Origin,
        SourceUnit, Statistic, SurfaceNode, Timing, UtcSecond,
    };
    use ala::ingest::Excerpt;
    use serde_json::Value;

    use super::*;

    struct Root(PathBuf);

    impl Drop for Root {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn config(root: &Root) -> Loaded<ValleySettings> {
        let dir = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../config"));
        let mut config = load_valley(&dir.join("project.yaml"), &dir.join("valley.yaml")).unwrap();
        config.node.root.clone_from(&root.0);
        config
    }

    fn hour(number: i64) -> UtcSecond {
        let start: UtcSecond = "2026-12-29T00:00:00Z".parse().unwrap();
        start.checked_add(number * 3600).unwrap()
    }

    /// The hours 0 to 9 of a run of ICON on four nodes, those in the south are colder.
    fn icon(store: &SnapshotStore, catalog: &mut Catalog) {
        let node = |index, lat, lon, surface_m| SurfaceNode {
            index,
            lat,
            lon,
            surface_m: Some(surface_m),
        };
        let nodes = vec![
            node(11, 42.45, 74.45, 3370.0),
            node(12, 42.45, 74.60, 3370.0),
            node(21, 42.60, 74.45, 3370.0),
            node(22, 42.60, 74.60, 3370.0),
        ];
        let geometry = Geometry::new(nodes, HeightCorrection::None).unwrap();
        catalog.put_geometry(&geometry).unwrap();
        let ready: UtcInstant = "2026-12-29T05:00:00Z".parse().unwrap();
        let mut records = Vec::new();
        let mut put = |variable: &str, level, timing, unit, values: [f32; 4]| {
            let excerpt = Excerpt::new(0.0, values.map(Some).to_vec()).unwrap();
            let contents = excerpt.encode().unwrap();
            records.push(FieldRecord {
                key: FieldKey {
                    source: "icon13".parse().unwrap(),
                    access: Access::NativeGrib,
                    grid: "r3b07".to_owned(),
                    place: geometry.place(),
                    run: hour(0),
                    member: None,
                    variable: variable.to_owned(),
                    level,
                    timing,
                },
                geometry: geometry.id(),
                unit,
                model_version: None,
                parser: "test-1".to_owned(),
                uri: "https://example.org/t".to_owned(),
                published_at: None,
                first_seen: ready,
                received_at: ready,
                decoded_at: ready,
                sha256: store.put_object(&contents).unwrap(),
                bytes: contents.len() as u64,
                rejection: None,
            });
        };
        for number in 0..=9 {
            let now = Timing::Instant(hour(number));
            let celsius = [263.15, 263.15, 267.15, 267.15];
            put(
                "T_2M",
                Level::AboveGroundM(2),
                now,
                SourceUnit::Kelvin,
                celsius,
            );
            if number > 0 {
                let sum = Interval::new(hour(0), hour(number)).unwrap();
                let unit = SourceUnit::KilogramPerSquareMetre;
                let amount = [number as f32; 4];
                put(
                    "TOT_PREC",
                    Level::Surface,
                    Timing::Over(sum, Statistic::Sum),
                    unit,
                    amount,
                );
            }
        }
        catalog
            .admit(Origin::Live, &records, || Some(ready))
            .unwrap();
    }

    fn read(config: &Loaded<ValleySettings>, cutoff: UtcHour) -> ala::store::Frozen {
        let station = &config.project.station;
        let place = format!("{} {} {}", station.lat, station.lon, station.elevation_m);
        let key = ForecastKey {
            cutoff,
            site: station.id.clone(),
            site_version: Sha256Digest::of(place.as_bytes()),
            variant: "baseline-1".to_owned(),
        };
        ForecastLog::open(&config.node.root)
            .unwrap()
            .read(&key)
            .unwrap()
            .unwrap()
    }

    #[test]
    fn forecast_is_kept_once_with_its_parts_and_gaps() {
        let base = std::env::temp_dir().join(format!("valley-hut-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let root = Root(base);
        let config = config(&root);
        let store = SnapshotStore::open(&root.0, config.node.mode).unwrap();
        let mut catalog = Catalog::open(&root.0, config.node.mode).unwrap();
        icon(&store, &mut catalog);
        let cutoff: UtcHour = hour(6).try_into().unwrap();
        catalog.close(cutoff).unwrap();
        let snapshot = Sha256Digest::of(b"snapshot");
        let at = |text: &str| -> Option<UtcInstant> { Some(text.parse().unwrap()) };
        let first = at("2026-12-29T06:00:07.25Z");
        let frozen = freeze(&config, (&store, &catalog), (cutoff, snapshot), || first);
        assert_eq!(frozen.unwrap(), Some(4));
        let kept = read(&config, cutoff);
        assert_eq!((kept.frozen_at, kept.snapshot), (first.unwrap(), snapshot));
        assert_eq!(kept.hours.len(), 84);

        // The weights of the nodes give the temperature again.
        let details: Value = serde_json::from_str(&kept.details).unwrap();
        let run = &details["runs"][0];
        assert_eq!(
            (&run["source"], &run["fit"]),
            (&"icon13".into(), &"triangle".into())
        );
        let nodes = run["nodes"].as_array().unwrap();
        let expected: f64 = nodes
            .iter()
            .map(|node| {
                let celsius = if node["index"].as_u64() < Some(20) {
                    -10.0
                } else {
                    -6.0
                };
                node["weight"].as_f64().unwrap() * celsius
            })
            .sum();
        let temperature = kept.hours[0].temperature.clone().unwrap();
        assert!(
            (temperature - expected).abs() < 1e-4,
            "{temperature} {expected}"
        );
        assert!(-10.0 < temperature && temperature < -6.0);
        let hour: Value = serde_json::from_str(&kept.hours[1].details).unwrap();
        let voices = &hour["temperature"]["voices"];
        assert_eq!(voices[0]["missing"], "there is no fresh run");
        assert_eq!(voices[1]["run"], 0);
        assert_eq!(voices[1]["nodes"].as_array().unwrap().len(), nodes.len());
        assert_eq!(hour["water"]["values"], serde_json::json!([1.0]));
        assert_eq!(hour["wind"]["values"], Value::Null);

        // After the last lead every hour is kept as a gap with its reasons.
        for hour in &kept.hours[4..] {
            let reason = hour.temperature.clone().unwrap_err();
            assert!(
                reason.starts_with("gfs: there is no fresh run; icon: "),
                "{reason}"
            );
        }
        // Another attempt changes nothing.
        let late = at("2026-12-29T08:00:00Z");
        let again = freeze(&config, (&store, &catalog), (cutoff, snapshot), || late);
        assert_eq!(again.unwrap(), None);
        assert_eq!(read(&config, cutoff), kept);
    }
}
