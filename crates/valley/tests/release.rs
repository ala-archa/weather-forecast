//! The map out of the catalog through the real program: the same as the points, whole and
//! accepted by the store of releases. The data are synthetic.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ala::config::load_valley;
use ala::core::{PointHour, PointScenarios, Thresholds, chill};
use ala::domain::{
    Access, Ensemble, Family, FieldKey, FieldRecord, Flags, Geometry, HeightCorrection, Interval,
    Level, Mode, Origin, Phase, Sha256Digest, SourceUnit, Statistic, SurfaceNode, Timing, UtcHour,
    UtcInstant, UtcSecond, WindVector,
};
use ala::geo::{CELLS, Cell, Grid, LonLat, Zone};
use ala::ingest::{
    AIFS, Arrivals, Choice, ENSEMBLE_FIELDS, Excerpt, IFS_ENSEMBLE, IFS_GRID, MODELS, Quantity,
    Wanted, read_models,
};
use ala::store::{Catalog, ReleaseReader, ReleaseStore, SnapshotStore};
use ala::wire::{Expected, Hour, HourField, Manifest, Object, ObjectId, PlaneField, StaticField};

#[path = "../../ala/tests/common/relief.rs"]
mod library;

use library::{Library, Parts};

const CONFIG: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config");
const GEODATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../geo/data");

/// State of a node in its own directory.
struct Stand {
    base: PathBuf,
    cutoff: UtcHour,
    store: SnapshotStore,
    catalog: RefCell<Catalog>,
    origin: Origin,
    /// Hours after the cutoff when the fields come.
    ready_h: i64,
}

impl Drop for Stand {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

/// Six in the morning of yesterday: the clock of the program is the real one, and the
/// steps of the sources have to fall on the same hours every day.
fn cutoff() -> UtcHour {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let days = i64::try_from(now.as_secs()).unwrap() / 86_400;
    let epoch: UtcSecond = "1970-01-01T00:00:00Z".parse().unwrap();
    let time = epoch.checked_add((days - 1) * 86_400 + 6 * 3600).unwrap();
    time.try_into().unwrap()
}

impl Stand {
    fn new(name: &str, threads: u32) -> Self {
        let base = std::env::temp_dir().join(format!("release-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("root");
        fs::create_dir_all(&root).unwrap();
        fs::copy(
            Path::new(CONFIG).join("weather-forecast-project.yaml"),
            base.join("weather-forecast-project.yaml"),
        )
        .unwrap();
        let node =
            fs::read_to_string(Path::new(CONFIG).join("weather-forecast-valley.yaml")).unwrap();
        let node = node.replace(
            "root: /srv/weather-forecast",
            &format!("root: {}", root.display()),
        );
        let node = node.replace("threads: 20", &format!("threads: {threads}"));
        fs::write(base.join("weather-forecast-valley.yaml"), node).unwrap();
        Self {
            cutoff: cutoff(),
            store: SnapshotStore::open(&root, Mode::Shadow).unwrap(),
            catalog: RefCell::new(Catalog::open(&root, Mode::Shadow).unwrap()),
            origin: Origin::Live,
            ready_h: -1,
            base,
        }
    }

    fn hour(&self, number: i64) -> UtcSecond {
        self.cutoff.start().checked_add(number * 3600).unwrap()
    }

    /// Puts every field of a run up to the given lead, only the wanted leads of it.
    fn put(&self, one: &Run<'_>, fields: &[Wanted], last_h: u32) {
        let geometry = nodes(one.source);
        let mut catalog = self.catalog.borrow_mut();
        catalog.put_geometry(&geometry).unwrap();
        let ready: UtcInstant = self.hour(self.ready_h).into();
        let mut records = Vec::new();
        for field in fields {
            let leads: Vec<_> = field.leads.all().filter(|lead| *lead <= last_h).collect();
            for (place, &lead) in leads.iter().enumerate() {
                let time = |lead: u32| self.hour(one.start + i64::from(lead));
                let before = place.checked_sub(1).map(|place| leads[place]);
                // Of the sources only GFS has the gust of a moment.
                let timing = match (field.quantity, before) {
                    (Quantity::Water, None) => continue,
                    (Quantity::Water, Some(_)) => {
                        let sum = Interval::new(time(0), time(lead)).unwrap();
                        Timing::Over(sum, Statistic::Sum)
                    }
                    _ if !GUSTS.contains(&field.variable) => Timing::Instant(time(lead)),
                    (_, None) => continue,
                    (_, Some(before)) => {
                        // The outings know the gusts of the members only by the whole step.
                        let start = if one.source == IFS_ENSEMBLE {
                            before
                        } else {
                            lead - 1
                        };
                        let last = Interval::new(time(start), time(lead)).unwrap();
                        Timing::Over(last, Statistic::Max)
                    }
                };
                let (unit, values) = values(field, &geometry, one, lead);
                let contents = Excerpt::new(0.0, values).unwrap().encode().unwrap();
                records.push(FieldRecord {
                    key: FieldKey {
                        source: one.source.parse().unwrap(),
                        access: Access::NativeGrib,
                        grid: IFS_GRID.to_owned(),
                        place: geometry.place(),
                        run: time(0),
                        member: one.member,
                        variable: field.variable.to_owned(),
                        level: field.level,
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
                    sha256: self.store.put_object(&contents).unwrap(),
                    bytes: contents.len() as u64,
                    rejection: None,
                });
            }
        }
        catalog
            .admit(self.origin, &records, || Some(ready))
            .unwrap();
    }

    fn model(&self, source: &str, start: i64, last_h: u32) {
        let model = MODELS.iter().find(|one| one.source == source).unwrap();
        let mut fields = model.moments();
        fields.extend([model.water(), model.gust()]);
        let run = Run {
            source,
            start,
            member: None,
        };
        self.put(&run, &fields, last_h);
    }

    fn ensemble(&self, ensemble: Ensemble, start: i64, last_h: u32) {
        self.ensemble_of(ensemble, start, last_h, true);
    }

    fn ensemble_of(&self, ensemble: Ensemble, start: i64, last_h: u32, has_wind: bool) {
        let mut all = ENSEMBLE_FIELDS.iter();
        let mut fields = all.find(|one| one.ensemble == ensemble).unwrap().fields();
        let count = fields.len();
        fields.retain(|one| has_wind || !WINDS.contains(&one.variable));
        assert_eq!(fields.len(), if has_wind { count } else { count - 2 });
        for member in 0..ensemble.members() {
            let run = Run {
                source: ensemble.source(),
                start,
                member: Some(member.try_into().unwrap()),
            };
            self.put(&run, &fields, last_h);
        }
    }

    fn forecast(&self, cutoff: &str) -> Output {
        Command::new(env!("CARGO_BIN_EXE_weather-forecast-valley"))
            .arg("forecast")
            .args([
                self.base.join("weather-forecast-project.yaml"),
                self.base.join("weather-forecast-valley.yaml"),
            ])
            .args([GEODATA, cutoff])
            .arg(self.base.join("new"))
            .output()
            .unwrap()
    }
}

const WINDS: [&str; 4] = ["UGRD", "VGRD", "10u", "10v"];
const GUSTS: [&str; 3] = ["VMAX_10M", "wind_gusts_10m", "10fg"];

struct Run<'a> {
    source: &'a str,
    /// Hours after the cutoff.
    start: i64,
    member: Option<u16>,
}

/// Places like those of the real grids around the area.
fn nodes(source: &str) -> Geometry {
    let (side, step, shift) = match source {
        "icon13" => (21, 0.13, 0.01),
        "ifs_o1280" => (7, 0.09, 0.02),
        _ => (13, 0.25, 0.0),
    };
    let half = f64::from(side / 2);
    let node = |index: u32| {
        let [row, col] = [index / side, index % side].map(f64::from);
        // Rows of the triangular grids are shifted against each other.
        let shift = if (index / side).is_multiple_of(2) {
            shift
        } else {
            4.0 * shift
        };
        SurfaceNode {
            index,
            lat: 42.5 + (row - half) * step,
            lon: 74.5 + (col - half) * step + shift,
            surface_m: Some(2900.0 + 60.0 * row + 25.0 * col),
        }
    };
    Geometry::new((0..side * side).map(node).collect(), HeightCorrection::None).unwrap()
}

/// Weather that differs between the places, the hours, the sources and the members.
fn values(
    field: &Wanted,
    geometry: &Geometry,
    run: &Run<'_>,
    lead: u32,
) -> (SourceUnit, Vec<Option<f32>>) {
    let hour = f64::from(lead) + run.start as f64;
    let own = run.source.len() as f64 * 0.1 + f64::from(run.member.unwrap_or(0)) * 0.1;
    let air = |height_m: f64| {
        22.0 - 0.0062 * height_m + (hour / 24.0 * std::f64::consts::TAU).sin() * 3.0 + own
    };
    let pressure = |height_m: f64| 1013.25 * (1.0 - height_m / 44_330.0).powf(5.255);
    let value = |lat: f64, lon: f64, surface: f64| {
        let side = (lat - 42.5) * 2.0 + (lon - 74.5) * 3.0;
        // Levels stay the same all the time, so there are few files.
        let height = match field.level {
            Level::PressureHpa(hpa) => {
                44_330.0 * (1.0 - (f64::from(hpa) / 1013.25).powf(1.0 / 5.255))
            }
            _ => surface,
        };
        match field.quantity {
            Quantity::Temperature if matches!(field.level, Level::PressureHpa(_)) => {
                22.0 - 0.0062 * height + side + 273.15
            }
            Quantity::Temperature if ["DPT", "2d"].contains(&field.variable) => {
                air(height) + side - 2.0 + 273.15
            }
            Quantity::Temperature => air(height) + side + 273.15,
            Quantity::SpecificHumidity => 0.002,
            Quantity::Pressure => pressure(height) * 100.0,
            Quantity::Height => height + side,
            Quantity::Speed if GUSTS.contains(&field.variable) || field.variable == "GUST" => {
                12.0 + own + side
            }
            Quantity::Speed => 3.0 + own + side,
            Quantity::Direction => 250.0,
            Quantity::Percent => 60.0 + 5.0 * side,
            // Six dry hours, then six wet ones.
            Quantity::Water => {
                let wet = (0..lead).filter(|hour| hour / 6 % 2 == 1).count();
                wet as f64 * (0.2 + 0.05 * own)
            }
        }
    };
    let unit = match field.quantity {
        Quantity::Temperature => SourceUnit::Kelvin,
        Quantity::SpecificHumidity => SourceUnit::KilogramPerKilogram,
        Quantity::Pressure => SourceUnit::Pascal,
        Quantity::Height => SourceUnit::Metre,
        Quantity::Speed => SourceUnit::MetrePerSecond,
        Quantity::Direction => SourceUnit::Degree,
        Quantity::Percent => SourceUnit::Percent,
        Quantity::Water if run.source == IFS_ENSEMBLE => SourceUnit::MetreOfWater,
        Quantity::Water => SourceUnit::KilogramPerSquareMetre,
    };
    let scale = if unit == SourceUnit::MetreOfWater {
        0.001
    } else {
        1.0
    };
    let nodes = geometry.nodes().iter();
    let values =
        nodes.map(|one| Some((value(one.lat, one.lon, one.surface_m.unwrap()) * scale) as f32));
    (unit, values.collect())
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// What one place gives by itself, in the units of the map.
fn expected(point: &PointHour, scenarios: &PointScenarios) -> Vec<(HourField, Option<f64>)> {
    let wind = point.wind.values;
    let quantiles = scenarios.temperature.value;
    vec![
        (HourField::T2, point.temperature.values.map(|[one]| one)),
        (HourField::U10, wind.map(|[u, _]| u)),
        (HourField::V10, wind.map(|[_, v]| v)),
        (HourField::Rh2, point.humidity),
        (HourField::Ps, point.pressure.values.map(|[one]| one)),
        (HourField::Cloud, point.cloud.values.map(|[one]| one)),
        (HourField::Freezing, point.freezing.crossing.height()),
        (HourField::PWet, scenarios.wet.value.map(|one| one * 100.0)),
        (HourField::PGust, None),
        (HourField::TP10, quantiles.map(|[low, _, _]| low)),
        (HourField::TP90, quantiles.map(|[_, _, high]| high)),
    ]
}

fn half_a_step(field: HourField) -> f64 {
    let step = match field {
        HourField::Rh2 | HourField::Cloud | HourField::Freezing | HourField::PWet => 1.0,
        _ => 0.1,
    };
    step / 2.0 + 1e-9
}

#[test]
fn map_agrees_with_points_and_is_accepted() {
    let stand = Stand::new("map", 8);
    // The last hour with an end is 75.
    stand.model("gfs025", -6, 82);
    stand.model("icon13", -6, 82);
    stand.ensemble(Ensemble::Gefs025, -6, 12);
    let cutoff = stand.cutoff.to_string();
    let out = stand.forecast(&cutoff);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).contains("76 hours, 3 sources"),
        "{}",
        text(&out.stdout)
    );

    // The store of the hut applies all rules of the format.
    let config = load_valley(
        &stand.base.join("weather-forecast-project.yaml"),
        &stand.base.join("weather-forecast-valley.yaml"),
    );
    let config = config.unwrap();
    let grid = config.project.area.grid();
    let wanted = Expected {
        mode: Mode::Shadow,
        stream: config.node.stream.clone(),
        grid,
    };
    let mut store = ReleaseStore::open(&stand.base.join("root/outbox"), wanted, 120, 3).unwrap();
    let new = stand.base.join("new");
    let body = fs::read(new.join("manifest.json")).unwrap();
    let manifest = ala::wire::Manifest::parse(body).unwrap();
    store.import(&new, manifest.release().generated).unwrap();
    assert_eq!(manifest.hours(), 76);
    assert!(manifest.release().terrain.starts_with("cop30-rgi7-"));
    let sources = manifest.release().sources.iter();
    let sources: Vec<_> = sources.map(|one| one.id.to_string()).collect();
    assert_eq!(sources, ["gefs025", "gfs025", "icon13"]);

    let object = |id: ObjectId| {
        let entry = manifest.objects().iter().find(|one| one.id == id).unwrap();
        entry
            .unpack(&fs::read(new.join(format!("{id}.zst"))).unwrap())
            .unwrap()
    };
    let hours: Vec<Hour> = (0..76)
        .map(|number| match object(ObjectId::hour(number).unwrap()) {
            Object::Hour(hour) => hour,
            Object::Static(_) => panic!("not an hour"),
        })
        .collect();
    let Object::Static(terrain) = object(ObjectId::Static) else {
        panic!("not the ground")
    };
    let heights = fs::read(Path::new(GEODATA).join("area7_dem.f32le")).unwrap();
    let heights = heights.as_chunks::<4>().0;

    // Every place is read alone, without the nodes that only the others need.
    let mut seen = [0; 2];
    for (row, col) in [(51, 59), (0, 0), (0, 234), (234, 0), (234, 234), (114, 124)] {
        let cell = Cell::new(row, col).unwrap();
        let height = f64::from(f32::from_le_bytes(heights[cell.index()]));
        assert_eq!(terrain.get(StaticField::Height, cell), Some(height.round()));
        let place = LonLat::try_from(grid.center(cell)).unwrap();
        let found = compare(&stand, &hours, cell, (place, height));
        seen = [seen[0] + found[0], seen[1] + found[1]];
    }
    // The comparison of snow lines and of the wind chill has had something to compare.
    assert!(seen.iter().all(|count| *count > 20), "{seen:?}");

    // The next number is free only after the release has been taken.
    fs::remove_dir_all(&new).unwrap();
    let again = stand.forecast(&cutoff);
    assert!(
        text(&again.stdout).contains("release 2 from"),
        "{}",
        text(&again.stderr)
    );
}

fn compare(
    stand: &Stand,
    hours: &[Hour],
    cell: Cell,
    (place, height): (LonLat, f64),
) -> [usize; 2] {
    let choice = Choice {
        families: &Family::ALL,
        ensembles: &Ensemble::ALL,
        thresholds: Thresholds {
            wet: 0.1,
            gust: 15.0,
        },
        has_aifs_temperature: false,
        max_age_h: 24,
        arrivals: Arrivals::Kept,
    };
    let catalog = stand.catalog.borrow();
    let models = read_models(
        &catalog,
        &stand.store,
        &choice,
        (stand.cutoff, 84),
        &[place],
    );
    let models = models.unwrap();
    let spot = models.inputs.spot(place, height);
    let (mut exact, mut shown) = (0.0, 0.0);
    let (mut lines, mut chills) = (0, 0);
    for (number, hour) in (0..).zip(hours) {
        let air = models.inputs.hour(number).unwrap();
        let point = air.at(&spot);
        let scenarios = models.ensembles.hour(&air).unwrap().at(&spot);
        for (field, value) in expected(&point, &scenarios) {
            let found = hour.get(field, cell);
            let is_same = match (found, value) {
                (Some(found), Some(value)) => (found - value).abs() <= half_a_step(field),
                (None, None) => true,
                _ => false,
            };
            assert!(
                is_same,
                "{field:?} of {cell:?} at {number}: {found:?} {value:?}"
            );
        }
        let water = point.water.values.unwrap()[0];
        let on_map = hour.get(HourField::Precip, cell).unwrap();
        // Rounded together with its neighbours an hour may go either way.
        assert!((on_map - water).abs() < 0.01, "{on_map} {water}");
        exact += water;
        if water > 0.01 {
            let line = point.snowline.crossing;
            let state = hour.get(HourField::SnowState, cell);
            assert_eq!(state, Some(line.state().code().into()));
            let found = hour.get(HourField::Snowline, cell);
            assert_eq!(found, line.height().map(f64::round));
            lines += usize::from(found.is_some());
            let phase = hour.get(HourField::Phase, cell);
            assert_eq!(phase, Some(point.phase.code().into()));
        }
        let mean = point
            .wind
            .values
            .and_then(|[u, v]| WindVector::new(u, v).ok());
        let cold = chill(point.temperature.values.unwrap()[0], mean.unwrap().speed());
        let found = hour.get(HourField::Chill, cell);
        assert_eq!(found, cold.map(|one| (one * 10.0).round() / 10.0));
        chills += usize::from(found.is_some());
        shown += on_map;
        let gust = hour.get(HourField::Gust, cell).unwrap();
        assert!((gust - point.gust.unwrap().speed.ms()).abs() < 0.1 + 1e-9);
        let phase = hour.get(HourField::Phase, cell).unwrap() as i16;
        let flags = hour.get(HourField::Flags, cell).unwrap() as i16;
        let flags = Flags::try_from(flags).unwrap();
        assert!(flags.contains(Flags::UNCALIBRATED | Flags::MISSING_INPUT));
        // GLO-30 is what the project asks for, nothing stands in for it.
        assert!(!flags.contains(Flags::FALLBACK_DEM));
        assert!(!flags.contains(Flags::SYNTHETIC));
        let is_unknown = phase == Phase::Unknown.code();
        assert_eq!(flags.contains(Flags::PHASE_UNCERTAIN), is_unknown);
    }
    // At most half of a hundredth is lost in every block.
    assert!(
        (exact - shown).abs() < 0.005 * hours.len() as f64,
        "{exact} {shown}"
    );
    assert!(exact > 5.0, "{exact}");
    [lines, chills]
}

#[test]
fn nothing_is_left_when_a_main_hour_is_not_ready() {
    let stand = Stand::new("short", 8);
    stand.model("icon13", -6, 40);
    let out = stand.forecast(&stand.cutoff.to_string());
    assert!(!out.status.success());
    let error = text(&out.stderr);
    // The run has no sum for the hour after its last lead, 34 hours after the cutoff.
    let reason = "precip of hour 34 is known in 0 cells of 55225";
    let reason_of_gust = "gust of hour 34 is known in 0 cells of 55225";
    assert!(
        error.contains(reason) || error.contains(reason_of_gust),
        "{error}"
    );
    assert!(!stand.base.join("new").exists());
    // The hour that has not come yet has no release either.
    let late = stand.cutoff.checked_add(100).unwrap().to_string();
    let error = text(&stand.forecast(&late).stderr);
    assert!(error.contains("has not come yet"), "{error}");
}

impl Stand {
    /// Names a library in the settings, the file need not be there.
    fn name_relief(&self, sha256: &str) {
        let wind = format!(
            "min_valid_pct: 80\n  wind: {{file: relief.bin, sha256: \"{sha256}\", height_m: 1000, \
             from_ms: 0, full_ms: 1}}"
        );
        self.change("min_valid_pct: 80", &wind);
    }

    fn put_relief(&self, library: &Library) -> String {
        let bytes = library.bytes();
        fs::write(self.base.join("relief.bin"), &bytes).unwrap();
        Sha256Digest::of(&bytes).to_string()
    }

    /// The files of a new release, which goes away.
    fn released(&self) -> (Manifest, Vec<Hour>) {
        let out = self.forecast(&self.cutoff.to_string());
        assert!(out.status.success(), "{}", text(&out.stderr));
        let new = self.base.join("new");
        let manifest = fs::read(new.join("manifest.json")).unwrap();
        let manifest = Manifest::parse(manifest).unwrap();
        let hours = manifest.objects()[1..].iter().map(|entry| {
            let bytes = fs::read(new.join(format!("{}.zst", entry.id))).unwrap();
            match entry.unpack(&bytes).unwrap() {
                Object::Hour(hour) => hour,
                Object::Static(_) => panic!("not an hour"),
            }
        });
        let hours = hours.collect();
        fs::remove_dir_all(&new).unwrap();
        (manifest, hours)
    }
}

/// The owner has given up the wind of the members, the map must not notice it.
#[test]
fn release_is_the_same_without_the_wind_of_the_members() {
    let released = |name: &str, has_wind: bool| {
        let stand = Stand::new(name, 8);
        for source in ["gfs025", "icon13", "ifs025"] {
            stand.model(source, -6, 82);
        }
        stand.ensemble_of(Ensemble::Gefs025, -6, 84, has_wind);
        stand.ensemble_of(Ensemble::IfsEns025, -6, 84, has_wind);
        // The run before them has wind in any case, it must not come back instead.
        stand.ensemble(Ensemble::Gefs025, -18, 12);
        stand.released().0
    };
    let [usual, windless] =
        [("winds", true), ("windless", false)].map(|(name, has_wind)| released(name, has_wind));
    assert!(usual.hours() >= 72);
    let (one, other) = (usual.release(), windless.release());
    assert_eq!(one.sources.len(), 5);
    assert_eq!(one.sources, other.sources);
    // The digest of an object is that of its bytes.
    assert_eq!(usual.objects(), windless.objects());
}

impl Stand {
    /// The names of AIFS are those of IFS, its ground and its weather are not.
    fn aifs(&self, start: i64, last_h: u32) {
        let run = Run {
            source: "aifs025",
            start,
            member: None,
        };
        self.put(&run, &AIFS.fields(), last_h);
    }
}

#[test]
fn aifs_changes_the_temperature_of_the_release_and_nothing_else() {
    let filled = |name: &str| {
        let stand = Stand::new(name, 8);
        for source in ["gfs025", "icon13", "ifs025", "ifs_o1280"] {
            stand.model(source, -6, 84);
        }
        stand.ensemble(Ensemble::Gefs025, -6, 84);
        stand.ensemble(Ensemble::IfsEns025, -6, 84);
        stand
    };
    let (usual, _) = filled("aifs-none").released();
    let stand = filled("aifs-voice");
    stand.aifs(-6, 84);
    let (off, before) = stand.released();
    assert_eq!(off.release().sources, usual.release().sources);
    // The digest of an object is that of its bytes.
    assert_eq!(off.objects(), usual.objects());

    stand.change(
        "  aifs025: false\n  aifs_temperature: false\n",
        "  aifs025: true\n  aifs_temperature: true\n",
    );
    let (on, after) = stand.released();
    assert_eq!(on.hours(), off.hours());
    assert_eq!(on.objects()[0], off.objects()[0]);
    let sources = on.release().sources.iter();
    let sources: Vec<_> = sources.map(|one| one.id.to_string()).collect();
    assert_eq!(sources[0], "aifs025");
    assert!(sources.contains(&"ifs025".to_owned()), "{sources:?}");
    let changed = [
        HourField::T2,
        HourField::Chill,
        HourField::TP10,
        HourField::TP90,
        HourField::Flags,
    ];
    let mut warmer = 0;
    for (one, other) in before.iter().zip(&after) {
        for &field in HourField::ALL {
            let is_same = Grid::cells().all(|cell| one.get(field, cell) == other.get(field, cell));
            assert!(is_same || changed.contains(&field), "{field:?}");
        }
        for cell in Grid::cells() {
            let all = [HourField::TP10, HourField::T2, HourField::TP90];
            let [low, shown, high] = all.map(|field| other.get(field, cell).unwrap());
            assert!(low <= shown && shown <= high, "{low} {shown} {high}");
            warmer += usize::from(one.get(HourField::T2, cell).unwrap() != shown);
        }
    }
    assert!(warmer > CELLS, "{warmer}");
}

/// A fresh run of AIFS does not make a map of old fields a new one.
#[test]
fn aifs_alone_is_not_news() {
    let mut stand = Stand::new("aifs-news", 1);
    stand.change(
        "  aifs025: false\n  aifs_temperature: false\n",
        "  aifs025: true\n  aifs_temperature: true\n",
    );
    stand.ready_h = -13;
    stand.model("gfs025", -18, 96);
    stand.model("icon13", -18, 96);
    stand.ready_h = -1;
    stand.aifs(-6, 84);
    let out = stand.forecast(&stand.cutoff.to_string());
    let error = text(&out.stderr);
    assert!(!out.status.success());
    assert!(error.contains("no new run of the models"), "{error}");
}

#[test]
fn relief_changes_the_wind_of_the_release_and_nothing_else() {
    let stand = Stand::new("relief", 8);
    stand.model("gfs025", -6, 82);
    stand.model("icon13", -6, 82);
    let (before, usual) = stand.released();
    assert_eq!(before.release().wind, None);
    assert!(!text(before.body()).contains("\"wind\""));

    let grid = stand.grid();
    // The wind of GFS comes from 225 degrees. The cells go from calm to strong.
    let mut library = Library::even(grid, &[(0.0, 0.0, 0.0, 0); 8]);
    for (_, cells) in &mut library.directions {
        for (number, parts) in cells.iter_mut().enumerate() {
            let along = number as f32 / CELLS as f32;
            *parts = (3.0 * along, 0.0, 0.01, 0);
        }
    }
    let unknown = Cell::new(80, 90).unwrap();
    library.directions[5].1[unknown.index()] = library::UNKNOWN;
    let back = Cell::new(200, 10).unwrap();
    library.directions[5].1[back.index()].3 = 2;
    // No wind comes from there.
    let other = Cell::new(200, 11).unwrap();
    library.directions[1].1[other.index()].3 = 2;
    let digest = stand.put_relief(&library);
    stand.name_relief(&digest);
    let (after, hours) = stand.released();
    let wind = after.release().wind.clone().unwrap();
    assert_eq!(wind, format!("relief-{}", &digest[..12]));
    assert_eq!(after.objects()[0], before.objects()[0]);
    assert_eq!(after.release().sources, before.release().sources);

    let changed = [
        HourField::U10,
        HourField::V10,
        HourField::Gust,
        HourField::Chill,
        HourField::Flags,
    ];
    let (mut colder, mut milder, mut kept) = (0, 0, 0);
    for (one, other) in usual.iter().zip(&hours) {
        for &field in HourField::ALL {
            if !changed.contains(&field) {
                let is_same =
                    Grid::cells().all(|cell| one.get(field, cell) == other.get(field, cell));
                assert!(is_same, "{field:?}");
            }
        }
        let speed = |hour: &Hour, cell| {
            let [u, v] = [HourField::U10, HourField::V10].map(|one| hour.get(one, cell).unwrap());
            u.hypot(v)
        };
        let flags = |hour: &Hour, cell| {
            Flags::try_from(hour.get(HourField::Flags, cell).unwrap() as i16).unwrap()
        };
        let [calm, strong] = [0, CELLS - 1].map(|index| Cell::from_index(index).unwrap());
        assert_eq!(speed(other, calm), 0.0);
        assert!(other.get(HourField::Gust, calm).unwrap() > 1.0);
        // The same wind high above everywhere: only the library tells the cells apart.
        let half = Cell::from_index(CELLS / 2).unwrap();
        assert!((speed(other, strong) - 2.0 * speed(other, half)).abs() < 0.3);
        assert!(speed(other, strong) > 1.0);
        assert!(!flags(other, strong).contains(Flags::WITHOUT_RELIEF));
        for cell in Grid::cells() {
            let is_marked = flags(other, cell).contains(Flags::WITHOUT_RELIEF);
            assert_eq!(is_marked, [unknown, back].contains(&cell), "{cell:?}");
        }
        assert!(!flags(one, unknown).contains(Flags::WITHOUT_RELIEF));
        assert!(flags(other, unknown).contains(Flags::WITHOUT_RELIEF));
        for field in changed {
            if field != HourField::Flags {
                assert_eq!(one.get(field, unknown), other.get(field, unknown));
            }
        }
        // Nobody has measured the calmness behind the ridges, so nothing becomes milder.
        for cell in Grid::cells() {
            let gusts = [one, other].map(|hour| hour.get(HourField::Gust, cell).unwrap());
            assert!(gusts[1] >= gusts[0], "{cell:?}: {gusts:?}");
            assert!(gusts[1] >= speed(other, cell) - 0.1, "{cell:?}: {gusts:?}");
            match [one, other].map(|hour| hour.get(HourField::Chill, cell)) {
                [Some(before), Some(after)] if after < before => {
                    // Both are made of rounded parts.
                    let gain = speed(other, cell) - speed(one, cell);
                    assert!(gain > -0.15, "{cell:?}: {gain}");
                    colder += 1;
                }
                [before, Some(after)] => {
                    assert!(before.is_none_or(|before| after == before), "{cell:?}");
                    kept += 1;
                    milder += usize::from(speed(other, cell) + 1.0 < speed(one, cell));
                }
                [before, None] => assert_eq!(before, None, "{cell:?}"),
            }
        }
    }
    let counts = [colder, kept, milder];
    assert!(counts.iter().all(|count| *count > 100), "{counts:?}");
    let out = stand.forecast(&stand.cutoff.to_string());
    let told = [text(&out.stdout), text(&out.stderr)].concat();
    let line = format!(
        "in {} cells of such an hour on average, in 1 of them the air goes back",
        CELLS - 1
    );
    assert!(told.contains(&line), "{told}");
    fs::remove_dir_all(stand.base.join("new")).unwrap();

    // Without the library everything is as it was, to the byte.
    let digest = format!("sha256: \"{digest}\"");
    let file = stand.base.join("weather-forecast-valley.yaml");
    let node = fs::read_to_string(&file).unwrap();
    let kept = node.lines().filter(|line| !line.contains(&digest));
    fs::write(&file, kept.collect::<Vec<_>>().join("\n")).unwrap();
    let (again, _) = stand.released();
    assert_eq!(again.objects(), before.objects());
    assert_eq!(again.release().wind, None);
}

#[test]
fn library_that_is_not_the_named_one_stops_the_forecast() {
    let stand = Stand::new("relief-refusals", 1);
    let grid = stand.grid();
    let plain: [Parts; 4] = [(1.0, 0.0, 0.0, 0); 4];
    let mut digest = "0".repeat(64);
    stand.name_relief(&digest);
    let refused = |reason: &str| {
        let out = stand.forecast(&stand.cutoff.to_string());
        assert!(!out.status.success());
        let error = text(&out.stderr);
        assert!(
            error.contains("relief.bin: ") && error.contains(reason),
            "{error}"
        );
    };
    refused("No such");
    let mut put = |library: &Library| {
        let found = stand.put_relief(library);
        stand.change(&digest, &found);
        digest = found;
    };
    put(&Library::even(
        Grid::new(Zone::DEFAULT, grid.west() + 30, grid.north()),
        &plain,
    ));
    refused("grid");
    put(&Library {
        is_trial: true,
        ..Library::even(grid, &plain)
    });
    refused("trial");
    let degrees: Vec<_> = (0..8).map(|number| number as f32 * 45.0).collect();
    put(&Library {
        is_trial: true,
        uneven: Some(degrees.clone()),
        ..Library::even(grid, &[plain[0]; 8])
    });
    refused("trial");
    let gap = degrees.iter().map(|one| one * 0.9).collect();
    put(&Library {
        uneven: Some(gap),
        ..Library::even(grid, &[plain[0]; 8])
    });
    refused("nothing between 283.5 and 0 degrees");
    // Another good library is not the one that was named.
    stand.put_relief(&Library::even(grid, &plain));
    refused("SHA-256");
}

/// A server without the profile of the stand, killed at the end.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Stand {
    fn grid(&self) -> Grid {
        let [project, node] = [
            "weather-forecast-project.yaml",
            "weather-forecast-valley.yaml",
        ]
        .map(|name| self.base.join(name));
        load_valley(&project, &node).unwrap().project.area.grid()
    }

    fn change(&self, from: &str, to: &str) {
        let file = self.base.join("weather-forecast-valley.yaml");
        let node = fs::read_to_string(&file).unwrap();
        assert_eq!(node.matches(from).count(), 1, "{from}");
        fs::write(file, node.replace(from, to)).unwrap();
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_weather-forecast-valley"));
        command.arg("run").args([
            self.base.join("weather-forecast-project.yaml"),
            self.base.join("weather-forecast-valley.yaml"),
        ]);
        command
    }

    /// Why the server does not start.
    fn refusal(&self) -> String {
        let out = self.command().output().unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty(), "it has been ready");
        text(&out.stderr)
    }

    /// One certificate for everything, nobody answers at the address of the hut.
    fn certify(&self) {
        let pem = |name: &str| self.base.join(name);
        let made = Command::new("openssl")
            .args(["req", "-x509", "-newkey", "ec", "-nodes", "-days", "2"])
            .args(["-pkeyopt", "ec_paramgen_curve:P-256"])
            .args(["-subj", "/CN=valley.test"])
            .arg("-keyout")
            .arg(pem("key.pem"))
            .arg("-out")
            .arg(pem("own.pem"))
            .output()
            .unwrap();
        assert!(made.status.success(), "{}", text(&made.stderr));
        let set = |from: &str, name: &str| self.change(from, pem(name).to_str().unwrap());
        set("/run/credentials/weather-forecast/server.pem", "own.pem");
        set("/run/credentials/weather-forecast/server.key", "key.pem");
        set("/etc/weather-forecast/sync-ca.pem", "own.pem");
    }
}

#[test]
fn server_does_not_start_without_what_it_needs() {
    let stand = Stand::new("refusals", 1);
    stand.change("mode: shadow", "mode: operational");
    let (unset, set) = ("clock_synced_file: null", "clock_synced_file: /none");
    stand.change(unset, set);
    stand.change("edge.test", "edge.ala.kg");
    assert!(stand.refusal().contains("use shadow"));
    assert!(!stand.base.join("root/lock").exists());
    stand.change("mode: operational", "mode: shadow");
    stand.change(set, unset);

    let data = stand.base.join("geodata");
    stand.change("/srv/weather-forecast-geodata", "geodata");
    let error = stand.refusal();
    assert!(error.contains("geodata/cop_all.tif: No such"), "{error}");
    fs::create_dir(&data).unwrap();
    let originals = ["cop_all.tif", "egm08_window.tif", "rgi_all.geojson"];
    for name in originals {
        fs::copy(Path::new(GEODATA).join(name), data.join(name)).unwrap();
    }
    let error = stand.refusal();
    assert!(error.contains("geodata/area7_dem.tif: "), "{error}");
    fs::copy(
        Path::new(GEODATA).join("area7_dem.tif"),
        data.join("area7_dem.tif"),
    )
    .unwrap();
    // The server looks for the library before it starts, and not at the first release.
    let node = fs::read(stand.base.join("weather-forecast-valley.yaml")).unwrap();
    stand.name_relief(&"0".repeat(64));
    let error = stand.refusal();
    assert!(error.contains("relief.bin: No such"), "{error}");
    fs::write(stand.base.join("weather-forecast-valley.yaml"), node).unwrap();
    let error = stand.refusal();
    let secret = "/run/credentials/weather-forecast/server.pem: ";
    assert!(error.contains(secret), "{error}");
    // Another surface is refused, however well it reads.
    let surface = data.join("cop_all.tif");
    let mut bytes = fs::read(&surface).unwrap();
    bytes.push(0);
    fs::write(&surface, bytes).unwrap();
    let error = stand.refusal();
    assert!(error.contains("not the file that was checked"), "{error}");
}

#[test]
fn server_runs_by_the_real_clock_and_the_prepared_ground() {
    let mut stand = Stand::new("server", 8);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let step = i64::try_from(now.as_secs()).unwrap() / 21_600 * 21_600;
    let step = UtcSecond::from_unix(step).unwrap();
    stand.cutoff = step.try_into().unwrap();
    // The last closed hour is up to five hours later.
    stand.model("gfs025", -6, 96);
    stand.model("icon13", -6, 96);
    stand.certify();
    stand.change("/srv/weather-forecast-geodata", GEODATA);

    let journal = stand.base.join("journal");
    let mut command = stand.command();
    command.stdout(fs::File::create(stand.base.join("ready")).unwrap());
    command.stderr(fs::File::create(&journal).unwrap());
    let mut server = Server(command.spawn().unwrap());
    let started = Instant::now();
    let journal = || fs::read_to_string(&journal).unwrap();
    while !journal().contains("release 1 from") {
        assert!(server.0.try_wait().unwrap().is_none(), "{}", journal());
        assert!(started.elapsed() < Duration::from_secs(90), "{}", journal());
        thread::sleep(Duration::from_millis(100));
    }
    let ready = fs::read_to_string(stand.base.join("ready")).unwrap();
    assert_eq!(ready.trim(), "ready");
    // A second one must not work on the same state.
    assert!(stand.refusal().contains("lock"));

    let manifest = ReleaseReader::new(stand.base.join("root/outbox"));
    let manifest = manifest.active().unwrap().unwrap();
    let release = manifest.manifest().release();
    assert_eq!(release.mode, Mode::Shadow);
    assert!(release.terrain.starts_with("cop30-rgi7-"));
    let age = release.generated.second().unix() - release.anchor.start().unix();
    assert!((0..2 * 3600).contains(&age), "{age}");
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let late = i64::try_from(now.as_secs()).unwrap() - release.generated.second().unix();
    assert!((0..120).contains(&late), "{late}");
}

/// Not a check: `tools/perf.py` takes the state of a stand from here, with the fields of
/// all models and both ensembles for two days. They come with the delay of the real ones.
#[test]
#[ignore = "prepares the measurements of tools/perf.py"]
fn state_for_measurements() {
    let root = PathBuf::from(std::env::var_os("PERF_ROOT").unwrap());
    let mut stand = Stand::new("measurements", 1);
    stand.cutoff = std::env::var("PERF_START").unwrap().parse().unwrap();
    stand.store = SnapshotStore::open(&root, Mode::Synthetic).unwrap();
    stand.catalog = RefCell::new(Catalog::open(&root, Mode::Synthetic).unwrap());
    stand.origin = Origin::Demo;
    let ifs = MODELS.iter().find(|one| one.source == "ifs025").unwrap();
    // The ensembles start twice a day and arrive last.
    let models = (-24..=42).step_by(6).map(|start| (start + 5, start, false));
    let ensembles = (-24..=36).step_by(12).map(|start| (start + 8, start, true));
    let mut runs: Vec<_> = models.chain(ensembles).collect();
    runs.sort_unstable();
    for (ready_h, start, is_ensemble) in runs {
        stand.ready_h = ready_h;
        if is_ensemble {
            for ensemble in Ensemble::ALL {
                stand.ensemble(ensemble, start, 96);
            }
            continue;
        }
        for model in &MODELS {
            stand.model(model.source, start, 96);
        }
        // The fields are the same, only the candidates of the temperature take them.
        let mut fields = ifs.moments();
        fields.extend([ifs.water(), ifs.gust()]);
        let run = Run {
            source: "aifs025",
            start,
            member: None,
        };
        stand.put(&run, &fields, 96);
    }
}
