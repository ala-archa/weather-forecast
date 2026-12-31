//! Usable levels of a model: T08 of the temperature addendum.

#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::PathBuf;

use ala::core::{NotRestored, Profile, ProfileError, Unusable};
use ala::domain::{
    Access, FieldKey, FieldRecord, Geometry, HeightCorrection, Level, Mode, Origin, Pressure,
    PressureUnit, Sha256Digest, SourceUnit, SurfaceNode, Timing, UtcInstant, UtcSecond,
};
use ala::ingest::{
    ColumnFields, Excerpt, GFS_COLUMN, ReadProfileError, read_profile, restore_levels,
};
use ala::store::{Catalog, SnapshotStore};

const GROUND: f64 = 3205.0;
const RUN: &str = "2026-12-29T00:00:00Z";
const LEAD_S: i64 = 3 * 3600;
/// Temperature falls by 6.5 °C per km from -5 °C at 3000 m.
const LEVELS: [(u16, f64); 8] = [
    (750, 2470.0),
    (700, 3010.0),
    (650, 3580.0),
    (600, 4190.0),
    (550, 4840.0),
    (500, 5550.0),
    (450, 6310.0),
    (400, 7140.0),
];

fn hpa(value: f64) -> Pressure {
    Pressure::new(value, PressureUnit::HPa).unwrap()
}

fn profile(ground: f64, bottom: f64, levels: &[(f64, f64)]) -> Result<Profile, ProfileError> {
    let levels = levels.iter().map(|&(p, z)| (hpa(p), Ok((z, -5.0))));
    Profile::new(ground, hpa(bottom), levels)
}

fn pressures(profile: &Profile) -> Vec<f64> {
    let levels = profile.levels().iter();
    levels.map(|level| level.pressure.hpa()).collect()
}

fn reasons(profile: &Profile) -> Vec<(f64, Unusable)> {
    let excluded = profile.excluded().iter();
    excluded.map(|(p, why)| (p.hpa(), why.clone())).collect()
}

#[test]
fn levels_at_the_ground_and_under_it_are_left_out() {
    // The pressure is that of the ground, then the height is that of the thermometer.
    // One sign is enough each time.
    let levels = [
        (750.0, 3100.0),
        (700.0, 3300.0),
        (650.0, 3207.0),
        (600.0, 3207.1),
        (500.0, 5000.0),
    ];
    let found = profile(GROUND, 700.0, &levels).unwrap();
    assert_eq!(pressures(&found), [600.0, 500.0]);
    let under = |p| (p, Unusable::Underground);
    assert_eq!(reasons(&found), [under(750.0), under(700.0), under(650.0)]);
    let high = profile(GROUND, 640.0, &[(650.0, 3500.0), (600.0, 4100.0)]).unwrap();
    assert_eq!(pressures(&high), [600.0]);
    let low = profile(GROUND, 900.0, &[(650.0, 3100.0), (600.0, 4100.0)]).unwrap();
    assert_eq!(pressures(&low), [600.0]);
}

#[test]
fn broken_order_is_not_repaired() {
    let broken = |pressure| Err(ProfileError::Disordered(pressure));
    let first = (650.0, 3600.0);
    for second in [(600.0, 3600.0), (600.0, 3500.0)] {
        assert_eq!(profile(GROUND, 680.0, &[first, second]), broken(600.0));
    }
    let swapped = [(600.0, 4200.0), first];
    assert_eq!(profile(GROUND, 680.0, &swapped), broken(650.0));
    let twice = [first, (650.0, 3700.0)];
    assert_eq!(profile(GROUND, 680.0, &twice), broken(650.0));
    // Under the ground the order says nothing.
    let deep = [(750.0, 3100.0), (700.0, 2900.0), first];
    assert_eq!(pressures(&profile(GROUND, 680.0, &deep).unwrap()), [650.0]);
    let no_ground = profile(f64::NAN, 680.0, &[first]);
    assert_eq!(no_ground, Err(ProfileError::NoSurfaceHeight));
}

#[test]
fn numbers_that_are_not_finite_are_left_out() {
    let levels = [
        (hpa(650.0), Ok((f64::NAN, -5.0))),
        (hpa(600.0), Ok((4190.0, f64::INFINITY))),
        (hpa(550.0), Ok((4840.0, -15.0))),
    ];
    let found = Profile::new(GROUND, hpa(680.0), levels).unwrap();
    assert_eq!(pressures(&found), [550.0]);
    assert_eq!(
        reasons(&found),
        [(650.0, Unusable::NotFinite), (600.0, Unusable::NotFinite)]
    );
}

/// Catalog with two nodes, the first of them has other values.
struct Stand {
    dir: PathBuf,
    geometry: Geometry,
}

impl Drop for Stand {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn run() -> UtcSecond {
    RUN.parse().unwrap()
}

fn geometry(ground: Option<f64>, correction: HeightCorrection) -> Geometry {
    let node = |index, surface_m| SurfaceNode {
        index,
        lat: 42.5,
        lon: 74.0 + f64::from(index) / 4.0,
        surface_m,
    };
    Geometry::new(vec![node(1, Some(900.0)), node(2, ground)], correction).unwrap()
}

impl Stand {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("ala-profile-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let geometry = geometry(Some(GROUND), HeightCorrection::None);
        let stand = Self { dir, geometry };
        stand.put("PRES", Level::Surface, SourceUnit::Pascal, Some(68_000.0));
        for (level, height) in LEVELS {
            let level = Level::PressureHpa(level);
            let celsius = -5.0 - (height - 3000.0) * 0.0065;
            stand.put("HGT", level, SourceUnit::Metre, Some(height));
            stand.put("TMP", level, SourceUnit::Kelvin, Some(celsius + 273.15));
        }
        stand
    }

    fn put(&self, variable: &str, level: Level, unit: SourceUnit, value: Option<f64>) {
        self.put_with(variable, level, unit, value, |_| {});
    }

    fn put_with(
        &self,
        variable: &str,
        level: Level,
        unit: SourceUnit,
        value: Option<f64>,
        change: impl Fn(&mut FieldRecord),
    ) {
        let values = vec![Some(1.0), value.map(|value| value as f32)];
        let contents = Excerpt::new(0.0, values).unwrap().encode().unwrap();
        let time: UtcInstant = "2026-12-29T05:00:00Z".parse().unwrap();
        let mut record = FieldRecord {
            key: FieldKey {
                source: "gfs025".parse().unwrap(),
                access: Access::NativeGrib,
                grid: "0p25".to_owned(),
                place: self.geometry.place(),
                run: run(),
                member: None,
                variable: variable.to_owned(),
                level,
                timing: Timing::Instant(run().checked_add(LEAD_S).unwrap()),
            },
            geometry: self.geometry.id(),
            unit,
            model_version: None,
            parser: "gfs-1".to_owned(),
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
        self.store().put_object(&contents).unwrap();
        let mut catalog = self.catalog();
        catalog.put_geometry(&self.geometry).unwrap();
        let now = || Some(time);
        catalog.admit(Origin::Live, &[record], now).unwrap();
    }

    fn store(&self) -> SnapshotStore {
        SnapshotStore::open(&self.dir, Mode::Shadow).unwrap()
    }

    fn catalog(&self) -> Catalog {
        Catalog::open(&self.dir, Mode::Shadow).unwrap()
    }

    fn read_as(
        &self,
        fields: &ColumnFields,
        lead_s: i64,
        geometry: &Geometry,
        node: u32,
    ) -> Result<Profile, ReadProfileError> {
        let source = "gfs025".parse().unwrap();
        let known = self.catalog().loaded(&source, run()).unwrap();
        let time = run().checked_add(lead_s).unwrap();
        let place = (geometry, node);
        read_profile(fields, &known, (run(), time), place, &self.store())
    }

    fn read(&self) -> Profile {
        self.read_as(&GFS_COLUMN, LEAD_S, &self.geometry, 2)
            .unwrap()
    }
}

#[test]
fn profile_of_the_catalog_has_its_units_and_no_underground() {
    let found = Stand::new("whole").read();
    assert_eq!(
        pressures(&found),
        [650.0, 600.0, 550.0, 500.0, 450.0, 400.0]
    );
    let level = found.levels()[1];
    assert!((level.height - 4190.0).abs() < 1e-9);
    assert!((level.temperature - -12.735).abs() < 1e-4, "{level:?}");
    let under = |p| (p, Unusable::Underground);
    assert_eq!(reasons(&found), [under(750.0), under(700.0)]);
}

#[test]
fn unusable_level_has_its_reason() {
    let stand = Stand::new("reasons");
    let (six, five) = (Level::PressureHpa(600), Level::PressureHpa(500));
    // The last revision counts, the good one before it does not come back.
    let (kelvin, metre) = (SourceUnit::Kelvin, SourceUnit::Metre);
    stand.put_with("TMP", six, kelvin, Some(900.0), |record| {
        record.rejection = Some("900 K is not possible".to_owned());
    });
    stand.put("HGT", five, metre, None);
    // Only a part of them is loaded.
    let more = ColumnFields {
        levels_hpa: &[650, 600, 500, 350],
        ..GFS_COLUMN
    };
    let found = stand.read_as(&more, LEAD_S, &stand.geometry, 2).unwrap();
    assert_eq!(pressures(&found), [650.0]);
    let rejected = Unusable::Rejected {
        variable: "TMP".to_owned(),
        reason: "900 K is not possible".to_owned(),
    };
    let absent = Unusable::Absent("HGT".to_owned());
    assert_eq!(
        reasons(&found),
        [(600.0, rejected), (500.0, absent.clone()), (350.0, absent)]
    );
}

#[test]
fn nothing_replaces_the_ground() {
    let stand = Stand::new("ground");
    let read = |lead_s, geometry: &Geometry, node| {
        let error = stand.read_as(&GFS_COLUMN, lead_s, geometry, node);
        error.unwrap_err()
    };
    let no_pressure = |error| {
        matches!(
            error,
            ReadProfileError::Profile(ProfileError::NoSurfacePressure(Unusable::Absent(_)))
        )
    };
    let no_height = |error| {
        matches!(
            error,
            ReadProfileError::Profile(ProfileError::NoSurfaceHeight)
        )
    };
    // The run has no such moment, the one before it is not taken instead.
    assert!(no_pressure(read(2 * LEAD_S, &stand.geometry, 2)));
    // The same nodes with another ground: these values are not theirs.
    let raised = geometry(Some(3249.0), HeightCorrection::None);
    assert!(no_pressure(read(LEAD_S, &raised, 2)));
    let unknown = geometry(None, HeightCorrection::None);
    assert!(no_height(read(LEAD_S, &unknown, 2)));
    let moved = geometry(Some(GROUND), HeightCorrection::Unknown);
    assert!(no_height(read(LEAD_S, &moved, 2)));
    let nowhere = read(LEAD_S, &stand.geometry, 3);
    assert!(matches!(nowhere, ReadProfileError::UnknownNode(3)));
}

#[test]
fn unexpected_unit_is_an_error() {
    let stand = Stand::new("unit");
    let level = Level::PressureHpa(550);
    // Geopotential instead of the height would be ten times larger.
    stand.put("HGT", level, SourceUnit::JoulePerKilogram, Some(47_500.0));
    let error = stand.read_as(&GFS_COLUMN, LEAD_S, &stand.geometry, 2);
    let error = error.unwrap_err();
    assert_eq!(error.to_string(), "HGT is in J kg**-1");
}

/// W28: the wind and the temperature of the catalog, 700 hPa is under this ground.
#[test]
fn levels_of_the_catalog_are_hidden_and_restored() {
    let stand = Stand::new("withheld");
    let speed = SourceUnit::MetrePerSecond;
    for (level, height) in LEVELS {
        let level = Level::PressureHpa(level);
        // 550 hPa has 3 m/s more than its neighbours tell.
        let more = if level == Level::PressureHpa(550) {
            3.0
        } else {
            0.0
        };
        stand.put("UGRD", level, speed, Some(height / 500.0 + more));
        stand.put("VGRD", level, speed, Some(0.0));
    }
    let restored = || {
        let source = "gfs025".parse().unwrap();
        let known = stand.catalog().loaded(&source, run()).unwrap();
        restore_levels(&GFS_COLUMN, &known, (&stand.geometry, 2), &stand.store()).unwrap()
    };
    let [low, high] = restored();
    assert_eq!((low.temperature.count, low.speed.count), (0, 0));
    assert_eq!(low.no_wind[&NotRestored::NoLevel], 1);
    assert_eq!((high.temperature.count, high.vector.count), (1, 1));
    assert!(high.temperature.largest < 1e-4);
    assert!((high.vector.largest - 3.0).abs() < 1e-5);
    assert!((high.speed.mean().unwrap() - 3.0).abs() < 1e-5);

    // Another moment has only the levels, without the pressure at the ground.
    let level = Level::PressureHpa(550);
    let later = |record: &mut FieldRecord| {
        record.key.timing = Timing::Instant(run().checked_add(2 * LEAD_S).unwrap());
    };
    stand.put_with("HGT", level, SourceUnit::Metre, Some(4840.0), later);
    let [_, high] = restored();
    assert_eq!(high.temperature.count, 1);
    assert_eq!(high.no_temperature[&NotRestored::NoGround], 1);
}
