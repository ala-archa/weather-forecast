//! Inputs of the forecast out of the catalog: T02 of the temperature addendum.

#![allow(clippy::unwrap_used)]

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;

use ala::core::{Absent, GustKind, PointHour};
use ala::domain::{
    Access, Family, FieldKey, FieldRecord, Flags, Geometry, HeightCorrection, Interval, Level,
    Mode, Origin, Sha256Digest, SourceUnit, Statistic, SurfaceNode, Timing, UtcHour, UtcInstant,
    UtcSecond,
};
use ala::geo::LonLat;
use ala::ingest::{Excerpt, Models, read_models};
use ala::store::{Catalog, SnapshotStore};

const HUT: LonLat = LonLat {
    lon: 74.5,
    lat: 42.5,
};
const GROUND: f64 = 3370.0;
const AT_2_M: Level = Level::AboveGroundM(2);
const AT_10_M: Level = Level::AboveGroundM(10);

fn at(text: &str) -> UtcInstant {
    format!("2026-12-29T{text}Z").parse().unwrap()
}

fn hour(number: i64) -> UtcSecond {
    at("00:00:00").second().checked_add(number * 3600).unwrap()
}

fn cutoff(number: i64) -> UtcHour {
    hour(number).try_into().unwrap()
}

struct Stand {
    dir: PathBuf,
    geometry: Geometry,
    /// Fields that wait for a common transaction, every one of them would be slow.
    pending: RefCell<Vec<(Geometry, FieldRecord)>>,
}

impl Drop for Stand {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// One node exactly at the place.
fn geometry(ground: f64, correction: HeightCorrection) -> Geometry {
    let node = SurfaceNode {
        index: 7,
        lat: HUT.lat,
        lon: HUT.lon,
        surface_m: Some(ground),
    };
    Geometry::new(vec![node], correction).unwrap()
}

type Field = (&'static str, Level, SourceUnit, f64);

impl Stand {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("ala-models-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let geometry = geometry(GROUND, HeightCorrection::None);
        Self {
            dir,
            geometry,
            pending: RefCell::default(),
        }
    }

    /// A field of the run that has started at the given hour, it is ready at the given time.
    fn put(&self, source: &str, run: i64, timing: Timing, field: Field, ready: &str) {
        self.put_with(source, run, timing, field, ready, |_| {});
    }

    fn put_with(
        &self,
        source: &str,
        run: i64,
        timing: Timing,
        (variable, level, unit, value): Field,
        ready: &str,
        change: impl Fn(&mut FieldRecord),
    ) {
        let contents = Excerpt::new(0.0, vec![Some(value as f32)]).unwrap();
        let contents = contents.encode().unwrap();
        let time = at(ready);
        let mut record = FieldRecord {
            key: FieldKey {
                source: source.parse().unwrap(),
                access: Access::NativeGrib,
                grid: "grid".to_owned(),
                place: self.geometry.place(),
                run: hour(run),
                member: None,
                variable: variable.to_owned(),
                level,
                timing,
            },
            geometry: self.geometry.id(),
            unit,
            model_version: None,
            parser: "test-1".to_owned(),
            uri: "https://example.org/t".to_owned(),
            published_at: None,
            first_seen: time,
            received_at: time,
            decoded_at: time,
            sha256: Sha256Digest::of(&contents),
            bytes: contents.len() as u64,
            rejection: None,
        };
        change(&mut record);
        let file = self.dir.join("objects").join(record.sha256.to_string());
        if !file.exists() {
            self.store().put_object(&contents).unwrap();
        }
        let field = (self.geometry.clone(), record);
        self.pending.borrow_mut().push(field);
    }

    /// Admits the pending fields in the order in which they have come.
    fn admit(&self, catalog: &mut Catalog) {
        let pending = self.pending.take();
        let together = |one: &(Geometry, FieldRecord), other: &(Geometry, FieldRecord)| {
            one.0.id() == other.0.id() && one.1.first_seen == other.1.first_seen
        };
        for fields in pending.chunk_by(together) {
            let (geometry, first) = &fields[0];
            catalog.put_geometry(geometry).unwrap();
            let records: Vec<_> = fields.iter().map(|(_, record)| record.clone()).collect();
            catalog
                .admit(Origin::Live, &records, || Some(first.first_seen))
                .unwrap();
        }
    }

    /// Temperature of GFS in °C at its first hours.
    fn gfs(&self, run: i64, celsius: f64, ready: &str) {
        for lead in 0..=12 {
            let timing = Timing::Instant(hour(run + lead));
            let field = ("TMP", AT_2_M, SourceUnit::Kelvin, celsius + 273.15);
            self.put("gfs025", run, timing, field, ready);
        }
    }

    fn store(&self) -> SnapshotStore {
        SnapshotStore::open(&self.dir, Mode::Shadow).unwrap()
    }

    fn read(&self, number: i64) -> Models {
        let mut catalog = Catalog::open(&self.dir, Mode::Shadow).unwrap();
        self.admit(&mut catalog);
        catalog.close(cutoff(number)).unwrap();
        let (store, families) = (self.store(), &Family::ALL);
        read_models(&catalog, &store, families, 24, (cutoff(number), 6), &[HUT]).unwrap()
    }

    fn point(&self, number: i64) -> PointHour {
        point(&self.read(number), 0)
    }
}

fn point(models: &Models, number: u32) -> PointHour {
    let spot = models.inputs.spot(HUT, GROUND);
    models.inputs.hour(number).unwrap().at(&spot)
}

#[track_caller]
fn close(found: Option<f64>, expected: f64) {
    let found = found.unwrap();
    assert!((found - expected).abs() < 1e-3, "{found} is not {expected}");
}

fn temperature(hour: &PointHour) -> Option<f64> {
    hour.temperature.values.map(|[one]| one)
}

#[test]
fn t02_only_what_was_ready_at_the_cutoff_is_used() {
    let stand = Stand::new("cutoff");
    stand.gfs(0, -6.0, "06:00:00");
    let before = stand.read(6);
    close(temperature(&point(&before, 0)), -6.0);
    // A new run, a correction and a new model come one millisecond after the cutoff.
    stand.gfs(6, 4.0, "06:00:00.001");
    let timing = Timing::Instant(hour(6));
    let wrong = ("TMP", AT_2_M, SourceUnit::Kelvin, 200.0);
    let reject = |record: &mut FieldRecord| record.rejection = Some("wrong".to_owned());
    stand.put_with("gfs025", 0, timing, wrong, "06:00:00.001", reject);
    let icon = ("T_2M", AT_2_M, SourceUnit::Kelvin, 283.15);
    stand.put("icon13", 0, timing, icon, "06:00:00.001");
    let again = stand.read(6);
    for number in 0..6 {
        assert_eq!(point(&again, number), point(&before, number));
    }
    let revisions = |models: &Models| {
        let origins = models.origins.iter();
        origins
            .map(|one| (one.start, one.revisions, one.ready_at))
            .collect::<Vec<_>>()
    };
    assert_eq!(revisions(&again), revisions(&before));
    assert_eq!(again.origins[0].ready_at, at("06:00:00"));
    // The next cutoff takes the later run, the old one is kept behind it.
    let next = stand.read(7);
    close(temperature(&point(&next, 0)), 4.0);
    assert_eq!(next.origins.len(), 3);
    assert_ne!(next.origins[1].revisions, before.origins[0].revisions);
}

#[test]
fn rejected_field_does_not_bring_its_former_revision_back() {
    let stand = Stand::new("rejected");
    stand.gfs(0, -6.0, "05:00:00");
    let timing = Timing::Instant(hour(7));
    let field = ("TMP", AT_2_M, SourceUnit::Kelvin, 900.0);
    let reject = |record: &mut FieldRecord| record.rejection = Some("impossible".to_owned());
    stand.put_with("gfs025", 0, timing, field, "05:30:00", reject);
    let models = stand.read(6);
    close(temperature(&point(&models, 0)), -6.0);
    assert_eq!(temperature(&point(&models, 1)), None);
    close(temperature(&point(&models, 2)), -6.0);
}

#[test]
fn members_and_old_runs_have_no_voice() {
    let stand = Stand::new("voices");
    let field = |kelvin| ("TMP", AT_2_M, SourceUnit::Kelvin, kelvin);
    let timing = Timing::Instant(hour(6));
    let member = |record: &mut FieldRecord| record.key.member = Some(0);
    stand.put_with("gfs025", 0, timing, field(280.0), "05:00:00", member);
    let archive = |record: &mut FieldRecord| record.key.access = Access::PreviousRunsApi;
    stand.put_with("gfs025", 0, timing, field(281.0), "05:00:00", archive);
    // The experiment has no voice, whatever its fields are called.
    stand.put("aifs025", 0, timing, field(282.0), "05:00:00");
    assert!(stand.read(6).origins.is_empty());
    let stand = Stand::new("age");
    stand.put("gfs025", -18, timing, field(263.15), "05:00:00");
    close(temperature(&stand.point(6)), -10.0);
    // One hour later the run is older than a day.
    let late = Timing::Instant(hour(7));
    stand.put("gfs025", -18, late, field(263.15), "06:30:00");
    let point = stand.point(7);
    assert_eq!(point.temperature.voices[0], Err(Absent::NoRun));
}

#[test]
fn values_moved_by_the_source_are_refused() {
    let mut stand = Stand::new("moved");
    stand.geometry = geometry(GROUND, HeightCorrection::Applied);
    stand.gfs(0, -6.0, "05:00:00");
    let models = stand.read(6);
    assert!(models.origins.is_empty());
    assert_eq!(models.refused.len(), 1);
    assert_eq!(temperature(&point(&models, 0)), None);
}

#[test]
fn new_ground_of_a_run_is_not_mixed_with_the_former_one() {
    let mut stand = Stand::new("ground");
    stand.gfs(0, -6.0, "04:00:00");
    // The corrected run has another ground, only two of its hours have come so far.
    stand.geometry = geometry(GROUND + 100.0, HeightCorrection::None);
    for number in [6, 7] {
        let field = ("TMP", AT_2_M, SourceUnit::Kelvin, 273.15);
        stand.put(
            "gfs025",
            0,
            Timing::Instant(hour(number)),
            field,
            "05:00:00",
        );
    }
    let models = stand.read(6);
    assert_eq!(models.origins.len(), 2);
    close(temperature(&point(&models, 0)), 0.65);
    let later = point(&models, 2);
    close(temperature(&later), -6.0);
    assert_eq!(later.temperature.voices[0].unwrap().run, 1);
}

#[test]
fn damaged_field_is_absent_and_counted() {
    let stand = Stand::new("damaged");
    stand.gfs(0, -6.0, "05:00:00");
    let timing = Timing::Instant(hour(6));
    let clouds = ("TCDC", Level::Atmosphere, SourceUnit::Percent, 40.0);
    stand.put("gfs025", 0, timing, clouds, "05:00:00");
    // A foreign unit would give a wrong number.
    let pressure = ("PRES", Level::Surface, SourceUnit::Metre, 700.0);
    stand.put("gfs025", 0, timing, pressure, "05:00:00");
    let contents = Excerpt::new(0.0, vec![Some(40.0)]).unwrap().encode();
    let name = Sha256Digest::of(&contents.unwrap()).to_string();
    fs::write(stand.dir.join("objects").join(name), "damaged").unwrap();
    let models = stand.read(6);
    assert_eq!(models.origins[0].unreadable, 2);
    let point = point(&models, 0);
    close(temperature(&point), -6.0);
    assert_eq!((point.cloud.values, point.pressure.values), (None, None));
}

/// Every source has the same weather in its own names, units and forms.
#[test]
fn sources_agree_after_the_conversion() {
    use SourceUnit as Unit;
    let kelvin = |celsius: f64| celsius + 273.15;
    let saturation = ala::core::saturation;
    let relative = 100.0 * saturation(-8.0) / saturation(-5.0);
    let instants: [(&str, usize, Vec<Field>); 4] = [
        (
            "gfs025",
            1,
            vec![
                ("TMP", AT_2_M, Unit::Kelvin, kelvin(-5.0)),
                ("DPT", AT_2_M, Unit::Kelvin, kelvin(-8.0)),
                ("PRES", Level::Surface, Unit::Pascal, 66_950.0),
                ("UGRD", AT_10_M, Unit::MetrePerSecond, 5.0),
                ("VGRD", AT_10_M, Unit::MetrePerSecond, 0.0),
                ("TCDC", Level::Atmosphere, Unit::Percent, 40.0),
                ("GUST", Level::Surface, Unit::MetrePerSecond, 30.0),
            ],
        ),
        (
            "icon13",
            1,
            vec![
                ("T_2M", AT_2_M, Unit::Kelvin, kelvin(-5.0)),
                ("RELHUM_2M", AT_2_M, Unit::Percent, relative),
                ("PS", Level::Surface, Unit::Pascal, 66_950.0),
                ("U_10M", AT_10_M, Unit::MetrePerSecond, 5.0),
                ("V_10M", AT_10_M, Unit::MetrePerSecond, 0.0),
                ("CLCT", Level::Surface, Unit::Percent, 40.0),
            ],
        ),
        (
            "ifs_o1280",
            1,
            vec![
                ("temperature_2m", AT_2_M, Unit::Celsius, -5.0),
                ("relative_humidity_2m", AT_2_M, Unit::Percent, relative),
                ("surface_pressure", Level::Surface, Unit::Hectopascal, 669.5),
                ("wind_speed_10m", AT_10_M, Unit::MetrePerSecond, 5.0),
                ("wind_direction_10m", AT_10_M, Unit::Degree, 270.0),
                ("cloud_cover", Level::Atmosphere, Unit::Percent, 40.0),
            ],
        ),
        (
            "ifs025",
            3,
            vec![
                ("2t", AT_2_M, Unit::Kelvin, kelvin(-5.0)),
                ("2d", AT_2_M, Unit::Kelvin, kelvin(-8.0)),
                ("sp", Level::Surface, Unit::Pascal, 66_950.0),
                ("10u", AT_10_M, Unit::MetrePerSecond, 5.0),
                ("10v", AT_10_M, Unit::MetrePerSecond, 0.0),
                ("tcc", Level::Atmosphere, Unit::Fraction, 0.4),
            ],
        ),
    ];
    let over = |start, end, statistic| {
        Timing::Over(Interval::new(hour(start), hour(end)).unwrap(), statistic)
    };
    let sum = |start, end| over(start, end, Statistic::Sum);
    let gust = |start| over(start, start + 1, Statistic::Max);
    let speed = Unit::MetrePerSecond;
    // The water of the hour 7 is 2 mm, IFS025 has 6 mm in the hours 6 to 8.
    let water = Unit::KilogramPerSquareMetre;
    let periods: [(&str, Timing, Field); 8] = [
        ("gfs025", sum(0, 7), ("APCP", Level::Surface, water, 1.0)),
        ("gfs025", sum(0, 8), ("APCP", Level::Surface, water, 3.0)),
        (
            "icon13",
            sum(0, 7),
            ("TOT_PREC", Level::Surface, water, 5.0),
        ),
        (
            "icon13",
            sum(0, 8),
            ("TOT_PREC", Level::Surface, water, 7.0),
        ),
        ("icon13", gust(7), ("VMAX_10M", AT_10_M, speed, 12.0)),
        (
            "ifs_o1280",
            sum(7, 8),
            ("precipitation", Level::Surface, Unit::Millimetre, 2.0),
        ),
        (
            "ifs025",
            sum(0, 6),
            ("tp", Level::Surface, Unit::MetreOfWater, 0.001),
        ),
        (
            "ifs025",
            sum(0, 9),
            ("tp", Level::Surface, Unit::MetreOfWater, 0.007),
        ),
    ];
    for (source, step, fields) in &instants {
        let stand = Stand::new(source);
        for number in (6..=9).step_by(*step) {
            for field in fields {
                stand.put(source, 0, Timing::Instant(hour(number)), *field, "05:00:00");
            }
        }
        for (_, timing, field) in periods.iter().filter(|one| one.0 == *source) {
            stand.put(source, 0, *timing, *field, "05:00:00");
        }
        let models = stand.read(6);
        assert_eq!(models.origins[0].unreadable, 0, "{source}");
        let point = point(&models, 1);
        close(temperature(&point), -5.0);
        let [_, vapour, pressure] = point.air.values.unwrap();
        close(Some(vapour), saturation(-8.0));
        close(Some(pressure), 669.5);
        close(point.humidity, relative);
        let [u, v] = point.wind.values.unwrap();
        close(Some(u), 5.0);
        close(Some(v), 0.0);
        close(point.cloud.values.map(|[one]| one), 40.0);
        close(point.water.values.map(|[one]| one), 2.0);
        let is_long = point.water.flags.contains(Flags::DISAGGREGATED);
        assert_eq!(is_long, *source == "ifs025");
        let kind = point.gust.map(|gust| (gust.speed.ms(), gust.kind));
        let expected = match *source {
            "gfs025" => Some((30.0, GustKind::Proxy)),
            "icon13" => Some((12.0, GustKind::HourMaximum)),
            _ => None,
        };
        assert_eq!(kind, expected, "{source}");
    }
}

#[test]
fn levels_of_the_catalog_make_a_column() {
    let stand = Stand::new("levels");
    for number in [6, 9] {
        let timing = Timing::Instant(hour(number));
        let put = |field| stand.put("ifs025", 0, timing, field, "05:00:00");
        put(("2t", AT_2_M, SourceUnit::Kelvin, 275.15));
        put(("2d", AT_2_M, SourceUnit::Kelvin, 275.15));
        put(("sp", Level::Surface, SourceUnit::Pascal, 67_000.0));
        for (hpa, height, celsius) in [
            (700, 3000.0, 9.0),
            (600, 4372.0, -5.0),
            (500, 5500.0, -12.0),
        ] {
            let level = Level::PressureHpa(hpa);
            put(("gh", level, SourceUnit::Metre, height));
            put(("t", level, SourceUnit::Kelvin, celsius + 273.15));
            put(("q", level, SourceUnit::KilogramPerKilogram, 0.001));
            put(("u", level, SourceUnit::MetrePerSecond, 10.0));
            put(("v", level, SourceUnit::MetrePerSecond, 0.0));
        }
    }
    let models = stand.read(6);
    let spot = models.inputs.spot(HUT, GROUND + 500.0);
    let hour = models.inputs.hour(1).unwrap().at(&spot);
    // The level under the ground takes no part.
    close(temperature(&hour), -1.5);
    assert_eq!(hour.temperature.voices[2].unwrap().flags, Flags::NONE);
    close(hour.freezing.crossing.height(), 3372.0 + 2000.0 / 7.0);
    assert!(hour.air.values.is_some());
}
