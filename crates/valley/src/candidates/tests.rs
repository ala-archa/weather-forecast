use std::fs;

use ala::config::load_valley;
use ala::domain::{
    Access, FieldKey, FieldRecord, Geometry, HeightCorrection, Level, Origin, SourceUnit,
    SurfaceNode, Timing,
};
use ala::ingest::Excerpt;
use ala::store::Frozen;
use serde_json::Value;

use super::*;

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
}

impl Drop for Stand {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.config.node.root);
    }
}

impl Stand {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../config"));
        let mut config = load_valley(&dir.join("project.yaml"), &dir.join("valley.yaml")).unwrap();
        let root = format!("valley-candidates-{}-{name}", std::process::id());
        let root = std::env::temp_dir().join(root);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        config.node.root.clone_from(&root);
        Self {
            catalog: Catalog::open(&root, config.node.mode).unwrap(),
            store: SnapshotStore::open(&root, config.node.mode).unwrap(),
            config,
        }
    }

    /// The run of midnight with the same temperature at all nodes around the hut, whose
    /// ground is as high as that of the hut.
    fn put(&mut self, source: &str, variable: &str, leads: &[(i64, f64)], ready: &str) {
        let places = [(42.5, 74.5), (42.5, 74.75), (42.75, 74.5), (42.75, 74.75)];
        let node = |(index, (lat, lon)): (u32, (f64, f64))| SurfaceNode {
            index,
            lat,
            lon,
            surface_m: Some(3370.0),
        };
        let nodes = (0..).zip(places).map(node).collect();
        let geometry = Geometry::new(nodes, HeightCorrection::None).unwrap();
        self.catalog.put_geometry(&geometry).unwrap();
        let ready = at(ready);
        let record = |&(lead, celsius): &(i64, f64)| {
            let excerpt = Excerpt::new(0.0, vec![Some((celsius + 273.15) as f32); 4]).unwrap();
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
        Worker::new(&self.config, "temperature-t1".to_owned())
    }

    fn freeze(&self, time: &str) -> usize {
        self.catalog.close(cutoff(6)).unwrap();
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
    assert_eq!(stand.freeze("06:01:00"), variants().len());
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
    assert_eq!(stand.freeze("08:00:00"), 0);
    assert_eq!(stand.read("aifs025/native/k65"), kept);
}
