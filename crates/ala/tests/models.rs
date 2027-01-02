//! Inputs of the forecast out of the catalog: T02 of the temperature addendum.

#![allow(clippy::unwrap_used)]

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use ala::core::{
    Absent, Grid, GustKind, PointHour, PointScenarios, Thresholds, Told, Unshifted, Untold, told,
};
use ala::domain::{
    Access, Ensemble, Family, FieldKey, FieldRecord, Flags, Geometry, HeightCorrection, Interval,
    Level, Mode, Origin, Sha256Digest, SourceId, SourceUnit, Statistic, SurfaceNode, Timing,
    UtcHour, UtcInstant, UtcSecond,
};
use ala::geo::LonLat;
use ala::ingest::{
    AIFS, Arrivals, Choice, Excerpt, Models, SourceRuns, Thermometer, read_models, read_source,
    thermometers,
};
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
    /// Error that the next fields have.
    packing: Cell<f64>,
    /// Whether AIFS gives the temperature of IFS.
    has_aifs: Cell<bool>,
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
            packing: Cell::new(0.0),
            has_aifs: Cell::new(false),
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
        let contents = Excerpt::new(self.packing.get(), vec![Some(value as f32)]).unwrap();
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
        self.read_with(number, number, Arrivals::Kept)
    }

    fn read_with(&self, number: i64, closed: i64, arrivals: Arrivals<'_>) -> Models {
        let mut catalog = Catalog::open(&self.dir, Mode::Shadow).unwrap();
        self.admit(&mut catalog);
        catalog.close(cutoff(closed)).unwrap();
        let choice = Choice {
            families: &Family::ALL,
            ensembles: &Ensemble::ALL,
            thresholds: Thresholds {
                wet: 0.1,
                gust: 15.0,
            },
            has_aifs_temperature: self.has_aifs.get(),
            max_age_h: 24,
            arrivals,
        };
        let store = self.store();
        read_models(&catalog, &store, &choice, (cutoff(number), 6), &[HUT]).unwrap()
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
    // A correction does not make the run a new one.
    assert_eq!(next.origins[1].ready_at, at("06:00:00.001"));
    assert_eq!(next.origins[1].appeared_at, at("06:00:00"));
}

/// A run loaded a day later is of no use for the journal, but it may be replayed with a
/// delay that is told openly.
#[test]
fn assumed_delay_replaces_the_real_arrival() {
    let stand = Stand::new("assumed");
    stand.gfs(0, -5.0, "20:00:00");
    stand.gfs(6, -9.0, "20:00:00");
    let source: SourceId = "gfs025".parse().unwrap();
    let read = |number, delay_h: i64| {
        let delays_s = BTreeMap::from([(source.clone(), delay_h * 3600)]);
        let as_of = cutoff(21);
        let models = stand.read_with(
            number,
            21,
            Arrivals::Assumed {
                delays_s: &delays_s,
                as_of,
            },
        );
        let ready_at = models.origins.iter().map(|one| one.ready_at).max();
        (temperature(&point(&models, 0)), ready_at)
    };
    assert_eq!(
        temperature(&point(&stand.read_with(12, 21, Arrivals::Kept), 0)),
        None
    );
    let (found, ready_at) = read(10, 5);
    close(found, -5.0);
    assert_eq!(ready_at, Some(at("05:00:00")));
    // It comes exactly at the cutoff. Two more hours take it away again.
    let (found, ready_at) = read(11, 5);
    close(found, -9.0);
    assert_eq!(ready_at, Some(at("11:00:00")));
    close(read(11, 7).0, -5.0);
    assert_eq!(read(4, 5), (None, None));
    // Nothing is assumed about other sources.
    let none = BTreeMap::new();
    let arrivals = Arrivals::Assumed {
        delays_s: &none,
        as_of: cutoff(21),
    };
    assert!(stand.read_with(11, 21, arrivals).origins.is_empty());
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
        // Open-Meteo derives the pressure of the finer grid from the sea level.
        let own = (*source != "ifs_o1280").then_some(669.5);
        assert_eq!(point.pressure.values.is_some(), own.is_some(), "{source}");
        if let Some(own) = own {
            close(point.pressure.values.map(|[one]| one), own);
        }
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

fn scenarios(models: &Models, number: u32) -> PointScenarios {
    let spot = models.inputs.spot(HUT, GROUND);
    let air = models.inputs.hour(number).unwrap();
    models.ensembles.hour(&air).unwrap().at(&spot)
}

impl Stand {
    /// A field of a member, all are ready at 05:00.
    fn member(&self, source: &str, (run, member): (i64, u16), timing: Timing, field: Field) {
        let with_number = |record: &mut FieldRecord| record.key.member = Some(member);
        self.put_with(source, run, timing, field, "05:00:00", with_number);
    }

    /// Hours 6 and 9 of a member of IFS: the temperature at them and 3 mm between them.
    fn ifs_member(&self, source: &str, run: i64, member: Option<u16>, celsius: f64) {
        let ends = [(6, 0.001), (9, 0.004)];
        self.ifs_member_of(source, (run, member), celsius, (true, &ends));
    }

    fn ifs_member_of(
        &self,
        source: &str,
        (run, member): (i64, Option<u16>),
        celsius: f64,
        (has_wind, ends): (bool, &[(i64, f64)]),
    ) {
        let put = |timing, field| match member {
            Some(member) => self.member(source, (run, member), timing, field),
            None => self.put(source, run, timing, field, "05:00:00"),
        };
        let speed = SourceUnit::MetrePerSecond;
        for &(end, metres) in ends {
            let now = Timing::Instant(hour(end));
            put(now, ("2t", AT_2_M, SourceUnit::Kelvin, celsius + 273.15));
            if has_wind {
                put(now, ("10u", AT_10_M, speed, 3.0));
                put(now, ("10v", AT_10_M, speed, 4.0));
            }
            let sum = Interval::new(hour(run), hour(end)).unwrap();
            let sum = Timing::Over(sum, Statistic::Sum);
            let water = ("tp", Level::Surface, SourceUnit::MetreOfWater, metres);
            put(sum, water);
            let last = Interval::new(hour(end - 1), hour(end)).unwrap();
            let gust = (
                "10fg",
                AT_10_M,
                speed,
                if member > Some(40) { 16.0 } else { 14.0 },
            );
            put(Timing::Over(last, Statistic::Max), gust);
        }
    }
}

#[test]
fn control_of_ifs_comes_from_the_deterministic_run_only_when_there_is_no_own_one() {
    let new = |name| {
        let stand = Stand::new(name);
        stand.ifs_member("ifs025", 0, None, -5.0);
        for member in 1..=50 {
            stand.ifs_member("ifs_ens025", 0, Some(member), f64::from(member) - 10.0);
        }
        stand
    };
    let models = new("control").read(6);
    let found = scenarios(&models, 0);
    // The members are -9 to 40, the control -5 is among them. Their median is 15, the base
    // is -5, so all of them move by -20.
    let [low, middle, high] = found.temperature.value.unwrap();
    close(Some(low), -5.0 - 20.0);
    close(Some(middle), -5.0);
    close(Some(high), 35.0 - 20.0);
    assert_eq!(
        found.temperature.flags,
        Flags::DEGRADED | Flags::MISSING_INPUT
    );
    assert_eq!(found.temperature.voices[1].unwrap().base, Some(0));
    assert_eq!(found.wet.value, Some(1.0));
    // The maxima belong to the hours before 6 and 9 only.
    assert_eq!(found.gust.value, None);
    assert_eq!(scenarios(&models, 1).gust.value, None);
    let gust = scenarios(&models, 2).gust;
    close(gust.value, 10.0 / 51.0);
    assert_eq!(gust.voices[0], Err(Absent::NoRun));

    // One field of an own control is enough to refuse the other one.
    let stand = new("own-control");
    let now = Timing::Instant(hour(6));
    let field = ("2t", AT_2_M, SourceUnit::Kelvin, 273.15);
    stand.member("ifs_ens025", (0, 0), now, field);
    let found = scenarios(&stand.read(6), 1);
    assert_eq!((found.temperature.value, found.wet.value), (None, None));
}

#[test]
fn earlier_run_of_an_ensemble_is_read_only_for_what_is_missing() {
    let stand = Stand::new("complete");
    // The base has the hours of both runs.
    stand.ifs_member("ifs025", 0, None, 0.0);
    stand.ifs_member("ifs025", -12, None, 0.0);
    for run in [0, -12] {
        for member in 1..=50 {
            stand.ifs_member("ifs_ens025", run, Some(member), 0.0);
        }
    }
    let timing = Timing::Instant(hour(9));
    let field = ("2t", AT_2_M, SourceUnit::Kelvin, 900.0);
    let reject = |record: &mut FieldRecord| {
        record.key.member = Some(17);
        record.rejection = Some("impossible".to_owned());
    };
    stand.put_with("ifs_ens025", 0, timing, field, "05:30:00", reject);
    let models = stand.read(6);
    let found = scenarios(&models, 1);
    // The other values of the later run are complete.
    let runs = [&found.temperature.voices[1], &found.wet.voices[1]];
    assert_eq!(runs.map(|voice| voice.unwrap().run), [1, 0]);
    let start = |run: usize| models.ensemble_origins[run].start;
    assert_eq!([start(0), start(1)], [hour(0), hour(-12)]);
    // The hour 6 needs only its own moment, the hour 7 both of its neighbours.
    let runs = [0, 1].map(|number| scenarios(&models, number).temperature.voices[1]);
    assert_eq!(runs.map(|voice| voice.unwrap().run), [0, 1]);
}

/// The setting may change between two runs, in both directions.
#[test]
fn runs_with_and_without_wind_follow_each_other() {
    let read = |name: &str, later: bool, earlier: bool| {
        let stand = Stand::new(name);
        // All hours that are read, so that the later run is whole.
        let ends = [(6, 0.001), (9, 0.004), (12, 0.004)];
        for run in [0, -12] {
            // The control is the deterministic run, its wind is always there.
            stand.ifs_member_of("ifs025", (run, None), 0.0, (true, &ends));
        }
        for (run, has_wind) in [(0, later), (-12, earlier)] {
            for member in 1..=50 {
                let celsius = f64::from(member) / 10.0;
                let member = (run, Some(member));
                stand.ifs_member_of("ifs_ens025", member, celsius, (has_wind, &ends));
            }
        }
        stand.read(6)
    };
    let usual = read("wind-both", true, true);
    let gusts = scenarios(&usual, 2).gust;
    close(gusts.value, 10.0 / 51.0);
    for (name, later, earlier) in [
        ("wind-off", false, true),
        ("wind-on", true, false),
        ("wind-none", false, false),
    ] {
        let models = read(name, later, earlier);
        // Neither of them is a reason to read an earlier run.
        let starts = models.ensemble_origins.iter().map(|one| one.start);
        assert!(starts.eq([hour(0)]), "{name}");
        for number in 0..3 {
            let (found, before) = (scenarios(&models, number), scenarios(&usual, number));
            assert_eq!(found.temperature, before.temperature, "{name} {number}");
            assert_eq!(found.wet, before.wet, "{name} {number}");
            if later {
                assert_eq!(found.gust, before.gust, "{name} {number}");
            } else {
                assert_eq!(found.gust.value, None, "{name} {number}");
                assert_eq!(found.gust.voices[1], Err(Absent::NoWind));
            }
        }
    }
}

#[test]
fn sums_of_gefs_may_decrease_by_their_double_rounding() {
    let lowest = |later: f64| {
        let stand = Stand::new(&format!("gefs-{later}"));
        for member in 0..=30 {
            for (end, amount) in [(9, 0.09), (12, later)] {
                let over = Interval::new(hour(6), hour(end)).unwrap();
                let over = Timing::Over(over, Statistic::Sum);
                let water = SourceUnit::KilogramPerSquareMetre;
                let field = ("APCP", Level::Surface, water, amount);
                let step = if end == 9 { 0.005 } else { 0.05 };
                stand.packing.set(step);
                stand.member("gefs025", (0, member), over, field);
            }
        }
        scenarios(&stand.read(6), 3).wet
    };
    // The largest decrease that was found is dry weather.
    let dry = lowest(0.0);
    assert_eq!(dry.value, Some(0.0));
    // A larger one is damaged data and says nothing.
    let damaged = lowest(-0.03);
    assert_eq!(damaged.value, None);
    assert!(damaged.voices[0].is_err());
}

fn aifs(stand: &Stand, run: i64, valid: i64, celsius: f64) {
    let field = ("2t", AT_2_M, SourceUnit::Kelvin, celsius + 273.15);
    stand.put(
        "aifs025",
        run,
        Timing::Instant(hour(valid)),
        field,
        "05:00:00",
    );
}

impl Stand {
    fn source(&self, source: &Thermometer, number: i64) -> SourceRuns {
        let mut catalog = Catalog::open(&self.dir, Mode::Shadow).unwrap();
        self.admit(&mut catalog);
        catalog.close(cutoff(number)).unwrap();
        read_source(&catalog, &self.store(), source, 24, cutoff(number), HUT).unwrap()
    }
}

fn source_at(read: &SourceRuns, valid: i64) -> Result<Told, Untold> {
    let [_, _, found, ..] = told(&read.runs, Grid::Native, (hour(valid), GROUND));
    found
}

#[test]
fn t07_learned_model_stays_between_its_own_supports() {
    let stand = Stand::new("aifs-supports");
    for (valid, celsius) in [(6, -2.0), (12, 4.0), (18, 10.0)] {
        aifs(&stand, 0, valid, celsius);
    }
    let read = stand.source(&AIFS, 8);
    let found = source_at(&read, 9).unwrap();
    close(Some(found.temperature), 1.0);
    assert_eq!(found.supports, [hour(6), hour(12)]);
    let at_support = source_at(&read, 12).unwrap();
    assert_eq!(at_support.supports, [hour(12); 2]);
    let missing = Err(Untold::Unshifted(Unshifted::NoTemperature));
    assert_eq!(source_at(&read, 19), missing);

    // Neither a later support nor that of another run takes the place of the absent one.
    let stand = Stand::new("aifs-gap");
    for (run, valid) in [(0, 6), (0, 18), (-6, 12)] {
        aifs(&stand, run, valid, -2.0);
    }
    let read = stand.source(&AIFS, 8);
    assert_eq!(read.runs.len(), 2);
    assert_eq!(source_at(&read, 9), missing);
    // The run that has the hour itself still serves it.
    assert_eq!(source_at(&read, 12).unwrap().run, 1);
}

#[test]
fn t10_learned_model_does_not_touch_the_forecast() {
    let without = Stand::new("aifs-absent");
    without.gfs(0, -6.0, "05:00:00");
    let before = without.read(6);
    // Without it there is only a gap of its own.
    let own = without.source(&AIFS, 6);
    assert_eq!(source_at(&own, 6), Err(Untold::NoRun));
    let with = Stand::new("aifs-present");
    with.gfs(0, -6.0, "05:00:00");
    for valid in [6, 12] {
        aifs(&with, 0, valid, 3.0);
    }
    let after = with.read(6);
    assert_eq!(after.origins.len(), before.origins.len());
    for number in 0..6 {
        assert_eq!(point(&after, number), point(&before, number));
    }
    let own = source_at(&with.source(&AIFS, 6), 6).unwrap();
    close(Some(own.temperature), 3.0);
}

#[test]
fn t07_finer_grid_of_ifs_is_not_prolonged() {
    let stand = Stand::new("o1280-end");
    // A number after the last allowed lead is not taken even if it is there.
    for lead in 88..=91 {
        let field = ("temperature_2m", AT_2_M, SourceUnit::Celsius, -7.0);
        stand.put(
            "ifs_o1280",
            0,
            Timing::Instant(hour(lead)),
            field,
            "05:00:00",
        );
    }
    let mut sources = thermometers();
    let source = sources.find(|one| one.source == "ifs_o1280").unwrap();
    let read = stand.source(&source, 8);
    close(Some(source_at(&read, 90).unwrap().temperature), -7.0);
    let missing = Err(Untold::Unshifted(Unshifted::NoTemperature));
    assert_eq!(source_at(&read, 91), missing);
    assert!(!source.has_levels());
}

#[test]
fn single_source_has_the_rules_of_the_forecast() {
    let stand = Stand::new("source-rules");
    aifs(&stand, 0, 12, 4.0);
    let reject = |record: &mut FieldRecord| record.rejection = Some("impossible".to_owned());
    let field = ("2t", AT_2_M, SourceUnit::Kelvin, 200.0);
    let timing = Timing::Instant(hour(12));
    stand.put_with("aifs025", 0, timing, field, "05:30:00", reject);
    // The run is 25 hours old.
    aifs(&stand, -17, 12, -9.0);
    let read = stand.source(&AIFS, 8);
    assert_eq!(read.runs.len(), 1);
    assert_eq!((read.origins[0].fields, read.origins[0].unreadable), (1, 0));
    let missing = Err(Untold::Unshifted(Unshifted::NoTemperature));
    assert_eq!(source_at(&read, 12), missing);

    let mut moved = Stand::new("source-moved");
    moved.geometry = geometry(GROUND, HeightCorrection::Applied);
    aifs(&moved, 0, 12, 4.0);
    let read = moved.source(&AIFS, 8);
    assert_eq!((read.runs.len(), read.refused.len()), (0, 1));
}

/// A run of IFS with its column, every sixth hour of AIFS has the same names.
fn column(stand: &Stand, source: &str, (run, valid): (i64, i64), shift: f64, ready: &str) {
    let timing = Timing::Instant(hour(valid));
    let put = |field| stand.put(source, run, timing, field, ready);
    put(("2t", AT_2_M, SourceUnit::Kelvin, 268.15 + shift));
    put(("2d", AT_2_M, SourceUnit::Kelvin, 263.15 + shift));
    put(("sp", Level::Surface, SourceUnit::Pascal, 67_000.0));
    put(("10u", AT_10_M, SourceUnit::MetrePerSecond, 3.0 + shift));
    put(("10v", AT_10_M, SourceUnit::MetrePerSecond, 4.0 + shift));
    for (hpa, height, kelvin) in [(600, 4372.0, 262.15), (500, 5500.0, 254.15)] {
        let level = Level::PressureHpa(hpa);
        put(("gh", level, SourceUnit::Metre, height));
        put(("t", level, SourceUnit::Kelvin, kelvin - shift));
        put(("q", level, SourceUnit::KilogramPerKilogram, 0.001));
        put(("u", level, SourceUnit::MetrePerSecond, 10.0 + shift));
        put(("v", level, SourceUnit::MetrePerSecond, shift));
    }
}

/// GFS and IFS, and AIFS with a ground of its own if it is there.
fn with_aifs(name: &str, own: Option<(i64, Option<f64>)>) -> Stand {
    let mut stand = Stand::new(name);
    stand.gfs(0, -6.0, "05:00:00");
    for valid in [6, 9, 12, 15, 18] {
        column(&stand, "ifs025", (0, valid), 0.0, "05:00:00");
    }
    let Some((run, ground)) = own else {
        return stand;
    };
    let node = SurfaceNode {
        index: 7,
        lat: HUT.lat,
        lon: HUT.lon,
        surface_m: ground,
    };
    stand.geometry = Geometry::new(vec![node], HeightCorrection::None).unwrap();
    for valid in [6, 12, 18] {
        column(&stand, "aifs025", (run, valid), 5.0, "05:30:00");
    }
    stand
}

#[test]
fn aifs_takes_over_only_the_temperature_of_ifs() {
    let own = Some((0, Some(GROUND - 500.0)));
    let (without, with) = (with_aifs("voice-no", None), with_aifs("voice-yes", own));
    // Its last support is five hours before the cutoff, the steps of the others are shorter.
    for number in [6, 11] {
        let usual = without.read(number);
        // Loaded, but switched off.
        with.has_aifs.set(false);
        let off = with.read(number);
        assert_eq!(off.origins.len(), usual.origins.len());
        with.has_aifs.set(true);
        let on = with.read(number);
        assert_eq!(on.origins.len(), usual.origins.len() + 1);
        for hour in 0..6 {
            let before = point(&usual, hour);
            assert_eq!(point(&off, hour), before);
            let after = point(&on, hour);
            let voice = after.temperature.voices[2].unwrap();
            assert_eq!(voice.run, usual.origins.len());
            assert_eq!(&on.origins[voice.run].series.source.to_string(), "aifs025");
            assert_ne!(after.temperature.values, before.temperature.values);
            let temperature = before.temperature;
            assert_eq!(
                PointHour {
                    temperature,
                    ..after
                },
                before
            );
        }
    }
}

#[test]
fn ifs_stays_where_aifs_is_of_no_use() {
    let usual = point(&with_aifs("voice-usual", None).read(6), 1);
    for (name, own) in [
        // 25 hours before the cutoff.
        ("voice-old", (-19, Some(GROUND))),
        ("voice-ground", (0, None)),
    ] {
        let stand = with_aifs(name, Some(own));
        stand.has_aifs.set(true);
        assert_eq!(point(&stand.read(6), 1), usual, "{name}");
    }
    // It has come after the cutoff.
    let stand = with_aifs("voice-late", None);
    stand.has_aifs.set(true);
    for valid in [6, 12] {
        column(&stand, "aifs025", (0, valid), 5.0, "06:00:00.001");
    }
    assert_eq!(point(&stand.read(6), 1), usual);
    assert_ne!(point(&stand.read(7), 0).temperature, usual.temperature);
}
