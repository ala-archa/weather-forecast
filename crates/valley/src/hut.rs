//! The forecast for the hut before any correction. It is kept only here for the later
//! comparison with the measurements, nothing that is published depends on it.
//!
//! `baseline-1` always has the temperature of IFS itself, whatever the map shows: the
//! corrections and the experiments go on from it. What AIFS makes of it is kept beside it.

use std::error::Error;

use serde::Serialize;

use ala::config::{Algorithm, Loaded, Station, ValleySettings, ValleySources};
use ala::core::{
    Absent, Blend, GustKind, Line, PointHour, PointScenarios, Scenarios, Spot, Thresholds, Voice,
};
use ala::domain::{Family, Sha256Digest, UtcHour, UtcInstant};
use ala::geo::Fit;
use ala::ingest::{Arrivals, Choice, ControlPoint, Models, RunOrigin, read_models};
use ala::store::{Admission, Catalog, ForecastKey, ForecastLog, FrozenHour, SnapshotStore};

/// Which models have a voice in a forecast of the hut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Composition {
    /// Of the specification.
    Usual,
    /// The same with AIFS as the voice of IFS in the temperature.
    WithAifs,
}

impl Composition {
    const ALL: [Self; 2] = [Self::Usual, Self::WithAifs];

    /// Those that are kept with these settings, the usual one first. What the map shows
    /// makes no difference.
    pub fn kept(sources: &ValleySources) -> impl Iterator<Item = Self> {
        let has_aifs = sources.aifs025;
        let all = Self::ALL.into_iter();
        all.filter(move |one| *one == Self::Usual || has_aifs)
    }

    /// Name in the journal.
    pub fn variant(self) -> String {
        let common = Algorithm::Baseline1.id();
        match self {
            Self::Usual => common.to_owned(),
            Self::WithAifs => format!("{common}/aifs"),
        }
    }

    pub fn of_variant(variant: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|one| one.variant() == variant)
    }
}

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
    /// The scenarios name these runs by their positions, and `runs` as their bases.
    ensembles: Vec<RunDetails>,
    threshold_wet_mm: f64,
    threshold_gust_ms: f64,
    refused: Vec<String>,
}

#[derive(Serialize)]
pub struct RunDetails {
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
    scenarios: ScenariosDetails,
}

/// Numbers out of the members of the ensembles.
#[derive(Serialize)]
struct ScenariosDetails {
    /// 10, 50 and 90 % of the weight.
    temperature: ScenarioDetails<[f64; 3]>,
    /// Probabilities from 0 to 1.
    wet: ScenarioDetails<f64>,
    gust: ScenarioDetails<f64>,
}

#[derive(Serialize)]
struct ScenarioDetails<T> {
    value: Option<T>,
    flags: i16,
    /// In the order of `gefs025`, `ifs_ens025`.
    voices: Vec<EnsembleDetails>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum EnsembleDetails {
    Present {
        run: usize,
        base: Option<usize>,
        flags: i16,
        nodes: Vec<u32>,
    },
    Absent {
        missing: String,
    },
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

/// Contents of a forecast for the journal.
#[derive(Debug, PartialEq)]
pub struct Calculated {
    pub details: String,
    pub hours: Vec<FrozenHour>,
}

/// Calculates the forecast of a closed cutoff and keeps it, unless it is here already.
/// Returns the number of its hours with a temperature.
pub fn freeze(
    config: &Loaded<ValleySettings>,
    composition: Composition,
    (store, catalog): (&SnapshotStore, &Catalog),
    (cutoff, snapshot): (UtcHour, Sha256Digest),
    now: impl FnOnce() -> Option<UtcInstant>,
) -> Result<Option<usize>, Box<dyn Error>> {
    let mut log = ForecastLog::open(&config.node.root)?;
    let station = &config.project.station;
    let key = key(station, cutoff, composition.variant());
    if log.has(&key)? {
        return Ok(None);
    }
    let Calculated { details, hours } = calculate(
        config,
        composition,
        (store, catalog),
        cutoff,
        Arrivals::Kept,
    )?;
    let known = hours.iter().filter(|hour| hour.temperature.is_ok()).count();
    match log.freeze(&key, snapshot, (&details, &hours), now)? {
        Admission::New(_) => Ok(Some(known)),
        Admission::Repeated(_) => Ok(None),
        Admission::Conflict => Err("another forecast of the hour is already here".into()),
    }
}

/// The same inputs always give the same contents, nothing is kept.
pub fn calculate(
    config: &Loaded<ValleySettings>,
    composition: Composition,
    (store, catalog): (&SnapshotStore, &Catalog),
    cutoff: UtcHour,
    arrivals: Arrivals<'_>,
) -> Result<Calculated, Box<dyn Error>> {
    let (station, forecast) = (&config.project.station, &config.project.forecast);
    let clock = &config.project.clock;
    let count = clock.publish_hours + clock.reserve_hours;
    let models = read_models(
        catalog,
        store,
        &Choice {
            families: &forecast.primary_families,
            ensembles: &forecast.ensembles,
            thresholds: Thresholds {
                wet: forecast.threshold_wet_mm,
                gust: forecast.threshold_gust_ms,
            },
            has_aifs_temperature: composition == Composition::WithAifs,
            max_age_h: forecast.max_init_age_h,
            arrivals,
        },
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
        ensembles: ensemble_details(&models, &spot),
        threshold_wet_mm: forecast.threshold_wet_mm,
        threshold_gust_ms: forecast.threshold_gust_ms,
        refused: models.refused.clone(),
    };
    let writer = Writer {
        runs: &details.runs,
        ensembles: &details.ensembles,
    };
    let hours = (0..count)
        .map(|number| {
            let hour = models.inputs.hour(number)?;
            let scenarios = models.ensembles.hour(&hour)?;
            writer.hour(&hour.at(&spot), &scenarios.at(&spot))
        })
        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    let details = serde_json::to_string(&details)?;
    Ok(Calculated { details, hours })
}

/// Of one forecast for the hut, the variant names the way of the calculation.
pub fn key(station: &Station, cutoff: UtcHour, variant: String) -> ForecastKey {
    ForecastKey {
        cutoff,
        site: station.id.clone(),
        site_version: ControlPoint::hut(station.location(), station.elevation_m).version(),
        variant,
    }
}

impl RunDetails {
    /// The nodes that stand for the place are given by their positions with the weights.
    pub fn new(
        origin: &RunOrigin,
        fit: Option<Fit>,
        nodes: impl Iterator<Item = (usize, f64)>,
    ) -> Self {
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
        Self {
            source: origin.series.source.to_string(),
            run: origin.start.to_string(),
            access: origin.series.access,
            grid: origin.series.grid.clone(),
            geometry: origin.series.geometry.to_string(),
            revisions_sha256: origin.revisions.to_string(),
            fields: origin.fields,
            unreadable: origin.unreadable,
            ready_at: origin.ready_at.to_string(),
            fit: fit.map(|fit| match fit {
                Fit::Bilinear => "bilinear",
                Fit::Triangle => "triangle",
                Fit::Nearest => "nearest",
            }),
            nodes: nodes.collect(),
        }
    }
}

fn run_details(models: &Models, spot: &Spot) -> Vec<RunDetails> {
    let runs = models.inputs.runs().iter().map(|run| run.mesh);
    origin_details(runs, &models.origins, spot)
}

fn ensemble_details(models: &Models, spot: &Spot) -> Vec<RunDetails> {
    let runs = models.ensembles.runs().iter().map(|run| run.mesh);
    origin_details(runs, &models.ensemble_origins, spot)
}

fn origin_details(
    meshes: impl Iterator<Item = usize>,
    origins: &[RunOrigin],
    spot: &Spot,
) -> Vec<RunDetails> {
    let of_run = |(mesh, origin)| {
        let stencil = spot.stencil(mesh);
        let nodes = stencil.iter().flat_map(|stencil| stencil.nodes());
        RunDetails::new(origin, stencil.map(|one| one.fit), nodes)
    };
    meshes.zip(origins).map(of_run).collect()
}

struct Writer<'a> {
    runs: &'a [RunDetails],
    ensembles: &'a [RunDetails],
}

impl Writer<'_> {
    fn hour(
        &self,
        hour: &PointHour,
        scenarios: &PointScenarios,
    ) -> Result<FrozenHour, Box<dyn Error>> {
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
            scenarios: ScenariosDetails {
                temperature: self.scenarios(&scenarios.temperature),
                wet: self.scenarios(&scenarios.wet),
                gust: self.scenarios(&scenarios.gust),
            },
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

    fn scenarios<T: Copy>(&self, scenarios: &Scenarios<T>) -> ScenarioDetails<T> {
        let voices = scenarios.voices.iter().map(|voice| match voice {
            Ok(voice) => EnsembleDetails::Present {
                run: voice.run,
                base: voice.base,
                flags: voice.flags.code(),
                nodes: used_nodes(self.ensembles, voice.run, voice.nodes),
            },
            Err(reason) => EnsembleDetails::Absent {
                missing: reason.to_string(),
            },
        });
        ScenarioDetails {
            value: scenarios.value,
            flags: scenarios.flags.code(),
            voices: voices.collect(),
        }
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
            Ok(voice) => VoiceDetails::Present {
                run: voice.run,
                values: voice.values.to_vec(),
                flags: voice.flags.code(),
                nodes: used_nodes(self.runs, voice.run, voice.nodes),
                kind,
            },
            Err(reason) => VoiceDetails::Absent {
                missing: reason.to_string(),
            },
        }
    }
}

fn used_nodes(runs: &[RunDetails], run: usize, bits: u8) -> Vec<u32> {
    let nodes = runs.get(run).map(|run| &run.nodes);
    let nodes = nodes.into_iter().flatten().enumerate();
    let used = nodes.filter(|(slot, _)| bits >> slot & 1 == 1);
    used.map(|(_, node)| node.index).collect()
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
pub(crate) mod tests {
    use std::path::PathBuf;

    use ala::config::load_valley;
    use ala::domain::{
        Access, FieldKey, FieldRecord, Geometry, HeightCorrection, Interval, Level, Origin,
        SourceUnit, Statistic, SurfaceNode, Timing, UtcSecond,
    };
    use ala::ingest::Excerpt;
    use serde_json::Value;

    use super::*;

    pub struct Root(pub PathBuf);

    impl Root {
        pub fn new(name: &str) -> Self {
            let base = std::env::temp_dir().join(format!("valley-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&base);
            std::fs::create_dir_all(&base).unwrap();
            Self(base)
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub fn config(root: &Root) -> Loaded<ValleySettings> {
        let dir = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../config"));
        let mut config = load_valley(
            &dir.join("weather-forecast-project.yaml"),
            &dir.join("weather-forecast-valley.yaml"),
        )
        .unwrap();
        config.node.root.clone_from(&root.0);
        config
    }

    fn hour(number: i64) -> UtcSecond {
        let start: UtcSecond = "2026-12-29T00:00:00Z".parse().unwrap();
        start.checked_add(number * 3600).unwrap()
    }

    /// The first 9 hours of a run of ICON on four nodes. Those in the south are 4 degrees
    /// colder than the given ones in the north.
    pub fn icon(
        store: &SnapshotStore,
        catalog: &mut Catalog,
        (run, celsius): (i64, f64),
        ready: UtcInstant,
    ) {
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
                    run: hour(run),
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
            let now = Timing::Instant(hour(run + number));
            let north = (celsius + 273.15) as f32;
            let kelvin = [north - 4.0, north - 4.0, north, north];
            put(
                "T_2M",
                Level::AboveGroundM(2),
                now,
                SourceUnit::Kelvin,
                kelvin,
            );
            if number > 0 {
                let sum = Interval::new(hour(run), hour(run + number)).unwrap();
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

    /// Temperature of all members of IFS and of the run that they belong to, without wind.
    fn windless(store: &SnapshotStore, catalog: &mut Catalog, ready: UtcInstant) {
        // Six nodes around the hut, in the order of the rows.
        let nodes = (0..6).map(|number| {
            let (row, col) = (number / 2, number % 2);
            SurfaceNode {
                index: row * 10 + col,
                lat: 42.75 - 0.25 * f64::from(row),
                lon: 74.5 + 0.25 * f64::from(col),
                surface_m: Some(3370.0),
            }
        });
        let geometry = Geometry::new(nodes.collect(), HeightCorrection::None).unwrap();
        catalog.put_geometry(&geometry).unwrap();
        let excerpt = Excerpt::new(0.0, vec![Some(270.0); 6]).unwrap();
        let contents = excerpt.encode().unwrap();
        let sha256 = store.put_object(&contents).unwrap();
        let members = (1..=50).map(Some).chain([None]);
        let records = members.flat_map(|member| {
            let geometry = &geometry;
            [0, 3, 6, 9].map(|number| FieldRecord {
                key: FieldKey {
                    source: member.map_or("ifs025", |_| "ifs_ens025").parse().unwrap(),
                    access: Access::NativeGrib,
                    grid: ala::ingest::IFS_GRID.to_owned(),
                    place: geometry.place(),
                    run: hour(0),
                    member,
                    variable: "2t".to_owned(),
                    level: Level::AboveGroundM(2),
                    timing: Timing::Instant(hour(number)),
                },
                geometry: geometry.id(),
                unit: SourceUnit::Kelvin,
                model_version: None,
                parser: "test-1".to_owned(),
                uri: "https://example.org/t".to_owned(),
                published_at: None,
                first_seen: ready,
                received_at: ready,
                decoded_at: ready,
                sha256,
                bytes: contents.len() as u64,
                rejection: None,
            })
        });
        let records: Vec<_> = records.collect();
        catalog
            .admit(Origin::Live, &records, || Some(ready))
            .unwrap();
    }

    #[test]
    fn gusts_of_members_without_wind_are_a_gap_with_its_reason() {
        let root = Root::new("hut-windless");
        let config = config(&root);
        let store = SnapshotStore::open(&root.0, config.node.mode).unwrap();
        let mut catalog = Catalog::open(&root.0, config.node.mode).unwrap();
        let ready = "2026-12-29T05:00:00Z".parse().unwrap();
        windless(&store, &mut catalog, ready);
        let cutoff: UtcHour = hour(6).try_into().unwrap();
        catalog.close(cutoff).unwrap();
        let snapshot = Sha256Digest::of(b"snapshot");
        let now = || Some("2026-12-29T06:00:07Z".parse().unwrap());
        freeze(
            &config,
            Composition::Usual,
            (&store, &catalog),
            (cutoff, snapshot),
            now,
        )
        .unwrap();
        let kept = read(&config, cutoff);
        let hour: Value = serde_json::from_str(&kept.hours[1].details).unwrap();
        let scenarios = &hour["scenarios"];
        assert!(scenarios["temperature"]["value"].is_array(), "{scenarios}");
        assert_eq!(scenarios["gust"]["value"], Value::Null);
        assert_eq!(
            scenarios["gust"]["voices"][1]["missing"],
            "the wind of the members is not loaded"
        );
    }

    fn read(config: &Loaded<ValleySettings>, cutoff: UtcHour) -> ala::store::Frozen {
        ForecastLog::open(&config.node.root)
            .unwrap()
            .read(&key(
                &config.project.station,
                cutoff,
                "baseline-1".to_owned(),
            ))
            .unwrap()
            .unwrap()
    }

    #[test]
    fn forecast_is_kept_once_with_its_parts_and_gaps() {
        let root = Root::new("hut");
        let config = config(&root);
        let store = SnapshotStore::open(&root.0, config.node.mode).unwrap();
        let mut catalog = Catalog::open(&root.0, config.node.mode).unwrap();
        let ready = "2026-12-29T05:00:00Z".parse().unwrap();
        icon(&store, &mut catalog, (0, -6.0), ready);
        let cutoff: UtcHour = hour(6).try_into().unwrap();
        catalog.close(cutoff).unwrap();
        let snapshot = Sha256Digest::of(b"snapshot");
        let at = |text: &str| -> Option<UtcInstant> { Some(text.parse().unwrap()) };
        let first = at("2026-12-29T06:00:07.25Z");
        let frozen = freeze(
            &config,
            Composition::Usual,
            (&store, &catalog),
            (cutoff, snapshot),
            || first,
        );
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
        // Without the ensembles nothing is said about the chances.
        for number in ["temperature", "wet", "gust"] {
            let number = &hour["scenarios"][number];
            assert_eq!(number["value"], Value::Null);
            assert_eq!(number["voices"][1]["missing"], "there is no fresh run");
        }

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
        let again = freeze(
            &config,
            Composition::Usual,
            (&store, &catalog),
            (cutoff, snapshot),
            || late,
        );
        assert_eq!(again.unwrap(), None);
        assert_eq!(read(&config, cutoff), kept);
    }
}
