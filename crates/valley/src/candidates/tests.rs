use std::fs;

use ala::config::load_valley;
use ala::domain::{
    Access, FieldKey, FieldRecord, Geometry, HeightCorrection, Level, Origin, SourceUnit,
    SurfaceNode, Timing,
};
use ala::ingest::Excerpt;
use ala::store::{Archive, Frozen};
use serde_json::Value;

use super::*;
use crate::hut::Composition;

const READY: &str = "05:00:00";

fn at(time: &str) -> UtcInstant {
    format!("2026-12-29T{time}Z").parse().unwrap()
}

fn hour(number: i64) -> UtcSecond {
    at("00:00:00").second().checked_add(number * 3600).unwrap()
}

fn cutoff(number: i64) -> UtcHour {
    hour(number).try_into().unwrap()
}

struct Stand {
    config: Loaded<ValleySettings>,
    catalog: Catalog,
    store: SnapshotStore,
    /// Nodes of the models by the latitude and the longitude.
    places: Vec<(f64, f64)>,
}

impl Drop for Stand {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.config.node.root);
    }
}

impl Stand {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../config"));
        let mut config = load_valley(
            &dir.join("weather-forecast-project.yaml"),
            &dir.join("weather-forecast-valley.yaml"),
        )
        .unwrap();
        let root = format!("valley-candidates-{}-{name}", std::process::id());
        let root = std::env::temp_dir().join(root);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        config.node.root.clone_from(&root);
        // What was measured stays with the stream that the directory was made for.
        config.node.stream = "a-later-one".parse().unwrap();
        Self {
            catalog: Catalog::open(&root, config.node.mode).unwrap(),
            store: SnapshotStore::open(&root, config.node.mode).unwrap(),
            config,
            places: vec![(42.5, 74.5), (42.5, 74.75), (42.75, 74.5), (42.75, 74.75)],
        }
    }

    /// The run of midnight with the same temperature at all nodes, whose ground is as high
    /// as that of the hut.
    fn put(&mut self, source: &str, variable: &str, leads: &[(i64, f64)], ready: &str) {
        let node = |(index, (lat, lon)): (u32, (f64, f64))| SurfaceNode {
            index,
            lat,
            lon,
            surface_m: Some(3370.0),
        };
        let nodes = (0..).zip(self.places.clone()).map(node).collect();
        let geometry = Geometry::new(nodes, HeightCorrection::None).unwrap();
        self.catalog.put_geometry(&geometry).unwrap();
        let ready = at(ready);
        let record = |&(lead, celsius): &(i64, f64)| {
            let excerpt = Excerpt::new(
                0.0,
                vec![Some((celsius + 273.15) as f32); self.places.len()],
            )
            .unwrap();
            let contents = excerpt.encode().unwrap();
            FieldRecord {
                key: FieldKey {
                    source: source.parse().unwrap(),
                    access: Access::NativeGrib,
                    grid: "test".to_owned(),
                    place: geometry.place(),
                    run: hour(0),
                    member: None,
                    variable: variable.to_owned(),
                    level: Level::AboveGroundM(2),
                    timing: Timing::Instant(hour(lead)),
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
                sha256: self.store.put_object(&contents).unwrap(),
                bytes: contents.len() as u64,
                rejection: None,
            }
        };
        let records: Vec<_> = leads.iter().map(record).collect();
        self.catalog
            .admit(Origin::Live, &records, || Some(ready))
            .unwrap();
    }

    fn worker(&self) -> Worker {
        let worker = Worker::new(&self.config, "temperature-t1".to_owned()).unwrap();
        // The archive of the measurements is that of the directory.
        assert_eq!(worker.stream, self.config.node.state_stream);
        worker
    }

    fn close(&self) {
        let (root, stream) = (
            &self.config.node.root,
            self.config.node.state_stream.clone(),
        );
        self.catalog.close(cutoff(6)).unwrap();
        Archive::open(root, stream)
            .unwrap()
            .close(cutoff(6))
            .unwrap();
    }

    fn freeze(&self, time: &str) -> Count {
        self.close();
        let closed = (cutoff(6), Sha256Digest::of(b"snapshot"));
        self.worker().freeze(closed, || Some(at(time))).unwrap()
    }

    fn read(&self, variant: &str) -> Frozen {
        let key = hut::key(&self.config.project.station, cutoff(6), variant.to_owned());
        let log = ForecastLog::open(&self.config.node.root).unwrap();
        log.read(&key).unwrap().unwrap()
    }
}

#[track_caller]
fn close(found: &Result<f64, String>, expected: f64) {
    let found = found.clone().unwrap();
    assert!((found - expected).abs() < 1e-4, "{found} is not {expected}");
}

#[test]
fn learned_model_is_kept_in_all_ways() {
    let mut stand = Stand::new("aifs");
    stand.put("aifs025", "2t", &[(6, -2.0), (12, 4.0)], READY);
    assert_eq!(stand.freeze("06:01:00").new, planned());
    let kept = stand.read("aifs025/native/k65");
    assert_eq!((kept.frozen_at, kept.hours.len()), (at("06:01:00"), 84));
    close(&kept.hours[3].temperature, 1.0);
    let hour: Value = serde_json::from_str(&kept.hours[3].details).unwrap();
    assert_eq!(hour["leads_h"], serde_json::json!([6, 12]));
    let reason = "the model gives no temperature".to_owned();
    assert_eq!(kept.hours[7].temperature, Err(reason));
    let details: Value = serde_json::from_str(&kept.details).unwrap();
    assert_eq!(details["protocol"], "T1.2");
    let run = &details["sources"][0]["runs"][0];
    assert_eq!(
        (&run["source"], &run["fit"]),
        (&"aifs025".into(), &"bilinear".into())
    );
    assert_eq!(run["nodes"].as_array().unwrap().len(), 4);

    let nearest = stand.read("aifs025/nearest/raw");
    close(&nearest.hours[0].temperature, -2.0);
    let details: Value = serde_json::from_str(&nearest.details).unwrap();
    let nodes = details["sources"][0]["runs"][0]["nodes"]
        .as_array()
        .unwrap();
    assert_eq!((nodes.len(), &nodes[0]["index"]), (1, &0.into()));
    // Nothing takes the place of the absent levels.
    let profile = &stand.read("aifs025/native/profile").hours[0];
    assert!(
        profile
            .temperature
            .as_ref()
            .unwrap_err()
            .starts_with("there is no profile")
    );
    // Another attempt changes nothing.
    assert_eq!(stand.freeze("08:00:00"), Count::default());
    assert_eq!(stand.read("aifs025/native/k65"), kept);
}

/// Forecasts of a cutoff for all stations.
fn planned() -> usize {
    variants().len() + NEIGHBOURS.len() * neighbour_variants().len()
}

const LEADS: [i64; 2] = [6, 12];

/// The sources of T10, each with one temperature at both leads.
fn five() -> [(&'static str, &'static str, f64); 5] {
    [
        ("gfs025", "TMP", -6.0),
        ("icon13", "T_2M", -3.0),
        ("ifs_o1280", "temperature_2m", 0.0),
        ("ifs025", "2t", 9.0),
        ("aifs025", "2t", 3.0),
    ]
}

fn stand_without(name: &str, absent: &str) -> Stand {
    filled(Stand::new(name), absent)
}

fn filled(mut stand: Stand, absent: &str) -> Stand {
    for (source, variable, celsius) in five() {
        if source != absent {
            stand.put(source, variable, &LEADS.map(|lead| (lead, celsius)), READY);
        }
    }
    stand
}

impl Stand {
    fn baseline(&self, time: &str) -> Frozen {
        self.close();
        let models = (&self.store, &self.catalog);
        let closed = (cutoff(6), Sha256Digest::of(b"snapshot"));
        hut::freeze(&self.config, Composition::Usual, models, closed, || {
            Some(at(time))
        })
        .unwrap();
        self.read("baseline-1")
    }

    fn first(&self, variant: &str) -> Result<f64, String> {
        self.read(variant).hours[0].temperature.clone()
    }
}

#[test]
fn t10_mix_without_one_member_disappears_alone() {
    let whole = stand_without("whole", "");
    let baseline = whole.baseline("06:00:10");
    close(&baseline.hours[0].temperature, -3.0);
    assert_eq!((variants().len(), neighbour_variants().len()), (71, 14));
    let count = planned();
    assert_eq!(
        (count, whole.freeze("06:08:00")),
        (
            71 + 3 * 14,
            Count {
                new: count,
                late: 0
            }
        )
    );
    for grid in ["nearest", "native"] {
        close(&whole.first(&format!("trio/{grid}/k65")), -3.0);
        close(&whole.first(&format!("trio-ai/{grid}/k65")), -2.0);
        close(&whole.first(&format!("ifs025/{grid}/k65")), 9.0);
    }
    let trio = whole.read("trio/native/k65");
    let hour: Value = serde_json::from_str(&trio.hours[0].details).unwrap();
    assert_eq!(hour["parts"].as_array().unwrap().len(), 3);
    assert_eq!(hour["parts"][0]["run"], 0);
    // The forecast has not noticed the candidates.
    assert_eq!(whole.read("baseline-1"), baseline);

    let without = stand_without("without-aifs", "aifs025");
    assert_eq!(without.baseline("06:00:10").hours, baseline.hours);
    without.freeze("06:01:00");
    close(&without.first("trio/native/k65"), -3.0);
    let reason = "aifs025: there is no fresh run".to_owned();
    assert_eq!(without.first("trio-ai/native/k65"), Err(reason));

    // The coarser grid of IFS gets the voice in the forecast, but not in the mix.
    let without = stand_without("without-o1280", "ifs_o1280");
    close(&without.baseline("06:00:10").hours[0].temperature, 0.0);
    without.freeze("06:01:00");
    let reason = "ifs_o1280: there is no fresh run".to_owned();
    assert_eq!(without.first("trio/native/k65"), Err(reason));
    close(&without.first("trio-ai/native/k65"), -2.0);
}

#[test]
fn t02_late_calculation_sees_only_its_cutoff_and_keeps_its_own_time() {
    let in_time = stand_without("in-time", "");
    in_time.baseline("06:00:10");
    in_time.freeze("06:01:00");
    let mut late = stand_without("late", "");
    let baseline = late.baseline("06:00:10");
    // Comes one millisecond after the cutoff.
    late.put(
        "gfs025",
        "TMP",
        &LEADS.map(|lead| (lead, 20.0)),
        "06:00:00.001",
    );
    late.put("ifs_o1280", "temperature_2m", &[(7, 20.0)], "06:00:00.001");
    let count = planned();
    assert_eq!(
        late.freeze("09:00:00"),
        Count {
            new: count,
            late: count
        }
    );
    for variant in variants() {
        let (kept, expected) = (late.read(&variant), in_time.read(&variant));
        assert_eq!(kept.hours, expected.hours, "{variant}");
        assert_eq!(kept.details, expected.details, "{variant}");
        assert_eq!(kept.frozen_at, at("09:00:00"));
    }
    // The forecast itself stays in time.
    assert_eq!(late.read("baseline-1").frozen_at, baseline.frozen_at);
    assert!(is_in_time(cutoff(6), baseline.frozen_at, hour(7)));
}

#[test]
fn failure_of_a_source_is_kept_as_its_gap() {
    let stand = Stand::new("failure");
    let (read, failure) = (SourceRuns::default(), "the catalog is damaged".to_owned());
    let worker = stand.worker();
    let single = worker.single(
        (cutoff(6), &worker.station),
        Grid::Native,
        &read,
        Some(&failure),
    );
    let (ways, common) = single.unwrap();
    let mut hours = ways.iter().flatten();
    assert!(hours.all(|hour| hour.temperature == Err(failure.clone())));
    assert_eq!(common, vec![Err(failure); 84]);
    // Without a known time nothing is fixed.
    stand.close();
    let closed = (cutoff(6), Sha256Digest::of(b"snapshot"));
    assert!(worker.freeze(closed, || None).is_err());
}

impl Stand {
    fn read_at(&self, site: Site, variant: &str) -> Frozen {
        let station = neighbour(&self.config.project.station, site);
        let key = hut::key(&station, cutoff(6), variant.to_owned());
        let log = ForecastLog::open(&self.config.node.root).unwrap();
        log.read(&key).unwrap().unwrap()
    }
}

/// T15: the models have 3370 m everywhere, so the stations differ only by their heights.
#[test]
fn t15_every_station_has_a_column_at_its_own_height() {
    let mut stand = Stand::new("stations");
    let south = [(42.25, 74.25), (42.25, 74.5), (42.25, 74.75)];
    let west = [(42.5, 74.25), (42.75, 74.25)];
    stand.places.extend(south.into_iter().chain(west));
    let stand = filled(stand, "");
    stand.freeze("06:01:00");
    for site in NEIGHBOURS {
        let lower = 0.0065 * (3370.0 - site.height_m);
        for grid in ["nearest", "native"] {
            for (source, at_hut) in [("trio", -3.0), ("trio-ai", -2.0), ("ifs025", 9.0)] {
                let kept = stand.read_at(site, &format!("{source}/{grid}/k65"));
                close(&kept.hours[0].temperature, at_hut + lower);
                assert_eq!(kept.frozen_at, at("06:01:00"));
                let details: Value = serde_json::from_str(&kept.details).unwrap();
                assert_eq!(details["height_m"], site.height_m);
                assert_eq!(details["lat"], site.latitude);
            }
        }
    }
    // The hut keeps its own.
    close(&stand.first("trio/native/k65"), -3.0);
}

/// The nearest node of a cut-out that ends before the station says nothing about it.
#[test]
fn t15_station_outside_the_nodes_has_no_column() {
    let stand = stand_without("outside", "");
    stand.freeze("06:01:00");
    for site in NEIGHBOURS {
        for grid in ["nearest", "native"] {
            let kept = stand.read_at(site, &format!("gfs025/{grid}/k65"));
            let reason = "the place is too far from the nodes";
            assert_eq!(kept.hours[0].temperature, Err(reason.to_owned()));
            let mix = stand.read_at(site, &format!("trio/{grid}/k65"));
            assert!(mix.hours[0].temperature.is_err());
        }
    }
}

#[test]
fn t15_interrupted_stations_are_finished_later() {
    let stand = stand_without("interrupted", "");
    stand.close();
    let closed = (cutoff(6), Sha256Digest::of(b"snapshot"));
    let left = std::cell::Cell::new(variants().len());
    let failing = || {
        left.set(left.get().checked_sub(1)?);
        Some(at("06:01:00"))
    };
    assert!(stand.worker().freeze(closed, failing).is_err());
    let count = planned() - variants().len();
    assert_eq!(
        stand.freeze("06:02:00"),
        Count {
            new: count,
            late: 0
        }
    );
}

/// The names of the places are a part of the journal.
#[test]
fn stations_of_the_neighbourhood_belong_to_their_area() {
    let config = Stand::new("neighbours");
    let grid = config.config.project.area.grid();
    assert_eq!(neighbours(grid).unwrap(), NEIGHBOURS);
    assert_eq!(
        NEIGHBOURS.map(|one| one.name),
        ["Golubin", "Big Ala-Archa", "Adygene"]
    );
    // The same metres three zones to the east.
    let far = geo::Grid::new(
        serde_json::from_str("\"EPSG:32646\"").unwrap(),
        config.config.project.area.west,
        config.config.project.area.north,
    );
    assert_eq!(neighbours(far).unwrap(), []);
}

#[test]
fn another_area_has_only_its_own_station() {
    let mut stand = Stand::new("elsewhere");
    stand.config.project.area.crs = serde_json::from_str("\"EPSG:32646\"").unwrap();
    stand.put("aifs025", "2t", &[(6, -2.0), (12, 4.0)], READY);
    let count = variants().len();
    assert_eq!(stand.freeze("06:01:00").new, count);
    assert_eq!(stand.freeze("06:02:00"), Count::default());
}

/// What the map would show is kept beside the usual forecast and changes nothing in it.
#[test]
fn forecast_with_aifs_is_kept_beside_the_usual_one() {
    let usual = stand_without("beside-usual", "").baseline("06:00:10");
    let mut stand = stand_without("beside", "");
    // Whatever the map shows.
    stand.config.node.sources.aifs025 = true;
    stand.config.node.sources.aifs_temperature = true;
    let kept: Vec<_> = Composition::kept(&stand.config.node.sources).collect();
    assert_eq!(kept, [Composition::Usual, Composition::WithAifs]);
    assert_eq!(stand.baseline("06:00:10"), usual);
    let freeze = |time| {
        let closed = (cutoff(6), Sha256Digest::of(b"snapshot"));
        let models = (&stand.store, &stand.catalog);
        hut::freeze(&stand.config, Composition::WithAifs, models, closed, || {
            Some(at(time))
        })
        .unwrap()
    };
    assert_eq!(freeze("06:00:20"), Some(7));
    assert_eq!(freeze("06:00:30"), None);
    close(&stand.first("baseline-1/aifs"), -2.0);
    assert_eq!(stand.read("baseline-1"), usual);
    let details: Value = serde_json::from_str(&stand.read("baseline-1/aifs").details).unwrap();
    assert!(details["runs"].to_string().contains("aifs025"));
    assert!(!usual.details.contains("aifs025"));
    // The experiments keep what they have been told to.
    let count = stand.freeze("06:01:00");
    assert_eq!((count.new, count.late), (planned(), 0));

    stand.config.node.sources.aifs025 = false;
    let kept: Vec<_> = Composition::kept(&stand.config.node.sources).collect();
    assert_eq!(kept, [Composition::Usual]);
}
