//! The deterministic IFS: other names, units and intervals than those of GFS.

use ala::domain::Family;
use ala::ingest::IFS_COLUMN;

use super::super::super::product::IFS025;
use super::*;

/// Fields of the lead 0 and of all the others.
const START: usize = 8 + PROFILE;
const LATER: usize = 12 + PROFILE;
pub(super) const PROFILE: usize = 4 * 5;

/// A message as ECMWF makes it, on the surface or near it.
pub(super) fn near(name: &'static str, lead_h: u32) -> Message {
    let total = (0, lead_h, Some(1));
    let instant = (lead_h, lead_h, None);
    let (parameter, surface, period, value) = match name {
        "z" => ([0, 3, 4], (1, 0), instant, 31_434.216),
        "2t" => ([0, 0, 0], (103, 2), instant, 265.25),
        "2d" => ([0, 0, 6], (103, 2), instant, 260.5),
        "sp" => ([0, 3, 0], (1, 0), instant, 67_000.0),
        "10u" => ([0, 2, 2], (103, 10), instant, -3.5),
        "10v" => ([0, 2, 3], (103, 10), instant, 1.25),
        "10fg" => (
            [0, 2, 22],
            (103, 10),
            (lead_h.saturating_sub(1), lead_h, Some(2)),
            9.5,
        ),
        "10fg3" => ([0, 2, 22], (103, 10), (lead_h - 3, lead_h, Some(2)), 12.5),
        "tp" => ([0, 1, 193], (1, 0), total, 0.004),
        "sf" => ([0, 1, 198], (1, 0), total, 0.003),
        "ssrd" => ([0, 4, 7], (1, 0), total, 3.6e6),
        "tcc" => ([0, 6, 192], (1, 0), instant, 0.75),
        "lcc" => ([0, 6, 193], (1, 0), instant, 0.5),
        "mucape" => ([0, 7, 6], (17, 0), instant, 12.0),
        other => panic!("{other}"),
    };
    Message {
        name,
        place: String::new(),
        period,
        centre: 98,
        hour: 0,
        parameter,
        surface,
        to: if name == "tcc" { 8 } else { 255 },
        member: None,
        west: 180_000_000,
        value,
        is_window: false,
    }
}

pub(super) fn aloft(name: &'static str, level_hpa: u16, lead_h: u32) -> Message {
    let (parameter, value) = match name {
        // The same place as a height and as a geopotential.
        "gh" => ([0, 3, 5], 12_300.0 - 13.0 * f32::from(level_hpa)),
        "z" => (
            [0, 3, 4],
            9.80665 * (12_300.0 - 13.0 * f32::from(level_hpa)),
        ),
        "t" => ([0, 0, 0], 150.0 + 0.16 * f32::from(level_hpa)),
        "q" => ([0, 1, 0], 0.000_5),
        "u" => ([0, 2, 2], f32::from(level_hpa) / -100.0),
        "v" => ([0, 2, 3], 2.5),
        other => panic!("{other}"),
    };
    Message {
        place: level_hpa.to_string(),
        parameter,
        surface: (100, u32::from(level_hpa) * 100),
        value,
        ..near("2t", lead_h)
    }
    .named(name)
}

impl Message {
    pub(super) fn named(self, name: &'static str) -> Self {
        Self { name, ..self }
    }
}

/// Everything that a file has at a lead, as it is now.
pub(crate) fn messages(lead_h: u32) -> Vec<Message> {
    let gust = if lead_h > 90 { "10fg3" } else { "10fg" };
    let mut all: Vec<Message> = [
        "2t", "2d", "sp", "10u", "10v", gust, "tp", "tcc", "lcc", "ssrd", "sf", "mucape",
    ]
    .map(|name| near(name, lead_h))
    .to_vec();
    // The geopotential of the levels comes before that of the ground.
    for level in [850, 700, 600, 500, 400, 300] {
        for name in ["z", "gh", "t", "q", "u", "v"] {
            all.push(aloft(name, level, lead_h));
        }
    }
    if lead_h == 0 {
        all.push(near("z", 0));
    }
    all
}

fn publish(stand: &Stand, hour: u8, lead_h: u32, messages: &[Message]) {
    publish_of(&IFS025, stand, hour, lead_h, messages);
}

pub(crate) fn publish_of(
    product: &Product,
    stand: &Stand,
    hour: u8,
    lead_h: u32,
    messages: &[Message],
) {
    let Publisher::Ecmwf { class, stream } = product.publisher else {
        panic!("{}", product.source);
    };
    let (mut index, mut body) = (String::new(), Vec::new());
    for message in messages {
        let message = Message {
            hour,
            ..message.clone()
        };
        let place = if message.place.is_empty() {
            r#""levtype": "sfc""#.to_owned()
        } else {
            format!(r#""levelist": "{}", "levtype": "pl""#, message.place)
        };
        // The control has no number.
        let (kind, number) = match message.member {
            None => ("fc", String::new()),
            Some(0) => ("cf", String::new()),
            Some(member) => ("pf", format!("\"number\": \"{member}\", ")),
        };
        let bytes = message.bytes();
        index += &format!(
            "{{\"domain\": \"g\", \"date\": \"20261229\", \"time\": \"{hour:02}00\", \
             \"expver\": \"0001\", \"class\": \"{class}\", \"type\": \"{kind}\", \
             \"stream\": \"{stream}\", \"step\": \"{lead_h}\", {place}, {number}\"param\": \"{}\", \"_offset\": {}, \
             \"_length\": {}}}\n",
            message.name,
            body.len(),
            bytes.len()
        );
        body.extend(bytes);
    }
    let run = format!("2026-12-29T{hour:02}:00:00Z").parse().unwrap();
    let (path, index_path) = product.paths(run, lead_h, None);
    let files = &mut stand.site().files;
    files.insert(format!("/{index_path}"), index.into_bytes());
    files.insert(format!("/{path}"), body);
}

fn stand(name: &str, leads: &[u32]) -> Stand {
    let stand = Stand::empty(name, &IFS025);
    for lead_h in leads {
        publish(&stand, 0, *lead_h, &messages(*lead_h));
    }
    stand
}

#[test]
fn run_keeps_its_own_units_and_intervals() {
    let stand = stand("ifs-run", &[0, 3, 6]);
    let report = stand.load(6);
    assert!(report.is_complete(), "{report:?}");
    assert_eq!((report.new, report.known), (START + 2 * LATER, 0));
    // The model surface is one more.
    let fields = stand.fields(RUN);
    assert_eq!(fields.len(), report.new + 1);
    // Only every third hour is asked for.
    assert_eq!(stand.site().asked.len(), 3 + fields.len() + 1);

    use Level::{AboveGroundM, Atmosphere, Surface};
    let total = over(0, 6, Statistic::Sum);
    for (name, timing, level, unit, value) in [
        ("z", at(0), Surface, "m**2 s**-2", 31_434.216),
        ("2t", at(6), AboveGroundM(2), "K", 265.25),
        ("2d", at(6), AboveGroundM(2), "K", 260.5),
        ("sp", at(6), Surface, "Pa", 67_000.0),
        ("10u", at(6), AboveGroundM(10), "m s**-1", -3.5),
        ("10v", at(6), AboveGroundM(10), "m s**-1", 1.25),
        // Its hour is the last one of the three.
        (
            "10fg",
            over(5, 6, Statistic::Max),
            AboveGroundM(10),
            "m s**-1",
            9.5,
        ),
        ("tp", total, Surface, "m of water equivalent", 0.004),
        ("sf", total, Surface, "m of water equivalent", 0.003),
        ("ssrd", total, Surface, "J m**-2", 3.6e6),
        ("tcc", at(6), Atmosphere, "(0 - 1)", 0.75),
        ("lcc", at(6), Surface, "(0 - 1)", 0.5),
        ("mucape", at(6), Surface, "J kg**-1", 12.0),
    ] {
        let record = stand.field(name, timing);
        assert_eq!(record.key.level, level, "{name}");
        assert_eq!(record.unit.to_string(), unit, "{name}");
        assert_eq!(record.unit.to_string().parse(), Ok(record.unit));
        assert_eq!(stand.excerpt(&record).values(), &[Some(value); NODES]);
    }
    // Nothing has been collected at the start, the zeros of the file are not taken.
    let is_start = |one: &&Available| one.record.key.timing == at(0);
    assert_eq!(fields.iter().filter(is_start).count(), START + 1);
    // A repeated load knows everything, the ground of the model too.
    stand.site().asked.clear();
    assert_eq!(stand.load(6).known, report.new);
    assert!(stand.site().asked.is_empty());
}

#[test]
fn geopotential_of_the_ground_becomes_its_height_once() {
    let stand = stand("ifs-ground", &[0]);
    stand.load(0);
    let known = stand.fields(RUN);
    let geometry = stand.catalog().geometry(known[0].record.geometry).unwrap();
    assert!(known.iter().all(|one| one.record.geometry == geometry.id()));
    assert!(geometry.allows_correction());
    let ground = geometry.nodes()[0].surface_m.unwrap();
    assert!((ground - 3205.398).abs() < 1e-3, "{ground}");

    let store = SnapshotStore::open(&stand.dir, Mode::Shadow).unwrap();
    let place = (&geometry, geometry.nodes()[0].index);
    let times = (hour(0), hour(0));
    let profile = read_profile(&IFS_COLUMN, &known, times, place, &store).unwrap();
    let heights: Vec<f64> = profile.levels().iter().map(|one| one.height).collect();
    // 700 hPa is under the ground, the heights of the others are not divided.
    assert_eq!(heights, [4500.0, 5800.0, 7100.0]);
    assert!((profile.levels()[0].temperature - -27.15).abs() < 1e-4);
    assert_eq!(profile.excluded().len(), 1);
    // The levels have both forms of the height, one is enough.
    let is_z = |one: &&Available| one.record.key.variable == "z";
    assert_eq!(known.iter().filter(is_z).count(), 1);
}

#[test]
fn interval_of_the_gust_comes_from_the_message() {
    let gust = |stand: &Stand| {
        let mut fields = stand.fields(RUN);
        fields.retain(|one| one.record.key.variable.contains("fg"));
        let one = fields.pop().unwrap().record;
        assert!(fields.is_empty());
        (one.key.variable.clone(), one.key.timing)
    };
    let hourly = near("10fg", 3);
    let long = near("10fg3", 3);
    for (name, message, timing) in [
        ("now", hourly.clone(), over(2, 3, Statistic::Max)),
        ("long", long.clone(), over(0, 3, Statistic::Max)),
        // The name promises nothing.
        (
            "old",
            long.clone().named("10fg"),
            over(0, 3, Statistic::Max),
        ),
        (
            "odd",
            hourly.clone().named("10fg3"),
            over(2, 3, Statistic::Max),
        ),
    ] {
        let stand = stand(&format!("ifs-gust-{name}"), &[0]);
        let mut all = messages(3);
        all[5] = message;
        publish(&stand, 0, 3, &all);
        let report = stand.load(3);
        assert!(report.is_complete(), "{report:?}");
        assert_eq!(gust(&stand), ("10fg".to_owned(), timing), "{name}");
        stand.site().asked.clear();
        assert!(stand.load(3).is_complete());
        assert!(stand.site().asked.is_empty(), "{name}");
    }

    let run: UtcSecond = RUN.parse().unwrap();
    let variable = &IFS025.variables[5];
    let periods = variable.wanted(3).concat();
    let read = |message: &Message| {
        cut(
            &message.bytes(),
            area(),
            (&IFS025, variable, None),
            run,
            &periods,
        )
    };
    assert_eq!(read(&hourly).unwrap().period.start_h, 2);
    for (what, period) in [
        ("statistic", (2, 3, Some(1))),
        ("start", (1, 3, Some(2))),
        ("end", (2, 4, Some(2))),
        // A maximum at one moment is not a maximum.
        ("statistic", (3, 3, None)),
    ] {
        let wrong = Message {
            period,
            ..hourly.clone()
        };
        let error = read(&wrong).err().unwrap().to_string();
        assert!(error.ends_with(&format!("another {what}")), "{error}");
    }
}

#[test]
fn layers_are_told_apart() {
    let run: UtcSecond = RUN.parse().unwrap();
    for (position, name) in [(7, "tcc"), (11, "mucape")] {
        let variable = &IFS025.variables[position];
        let periods = variable.wanted(3).concat();
        let read = |message: &Message| {
            cut(
                &message.bytes(),
                area(),
                (&IFS025, variable, None),
                run,
                &periods,
            )
        };
        let good = near(name, 3);
        assert!(read(&good).is_ok(), "{name}");
        let on_ground = Message {
            surface: (1, 0),
            to: 255,
            ..good
        };
        let error = read(&on_ground).err().unwrap().to_string();
        assert!(error.ends_with("another level"), "{error}");
    }
}

/// What the archive of ECMWF really has: every contract lacks something of the next one.
#[test]
fn old_runs_give_what_they_have() {
    // There was no ground of the model before 2025: nothing is made up for it.
    let first = stand("ifs-2024", &[]);
    let mut all = messages(0);
    all.retain(|one| one.name != "z");
    publish(&first, 0, 0, &all);
    assert!(matches!(
        first.try_load(RUN, 0),
        Err(LoadError::NoSurface(_))
    ));
    // Neither does the geopotential of a level take its place.
    all.push(aloft("z", 700, 0));
    publish(&first, 0, 0, &all);
    assert!(matches!(
        first.try_load(RUN, 0),
        Err(LoadError::NoSurface(_))
    ));
    assert!(first.fields(RUN).is_empty());

    // In June of 2025 there were neither clouds nor snow, nor geopotential of the levels.
    let second = stand("ifs-2025", &[]);
    for lead_h in [0, 3] {
        let mut all = messages(lead_h);
        all.retain(|one| {
            !["tcc", "lcc", "sf"].contains(&one.name) && (one.name != "z" || one.place.is_empty())
        });
        publish(&second, 0, lead_h, &all);
    }
    let report = second.load(3);
    assert!(report.stopped.is_none(), "{report:?}");
    let absent = |lead_h| {
        let failures = report.failures.iter().filter(|one| one.lead_h == lead_h);
        failures.map(|one| one.field.clone()).collect::<Vec<_>>()
    };
    assert_eq!(absent(0), ["tcc", "lcc"]);
    assert_eq!(absent(3), ["tcc", "lcc", "sf"]);
    assert_eq!(report.new, START - 2 + LATER - 3);
}

#[test]
fn new_ground_starts_a_new_series_of_the_same_family() {
    let stand = stand("ifs-series", &[]);
    for (hour, ground) in [(0, 31_434.0), (6, 31_864.0), (12, 31_864.0)] {
        let mut all = messages(0);
        all.last_mut().unwrap().value = ground;
        publish(&stand, hour, 0, &all);
    }
    let series = |hour: u8| -> FieldSeries {
        let run = format!("2026-12-29T{hour:02}:00:00Z");
        assert_eq!(stand.try_load(&run, 0).unwrap().new, START);
        stand.fields(&run)[0].record.series()
    };
    let (first, second, third) = (series(0), series(6), series(12));
    assert_ne!(first, second);
    assert_eq!(second, third);
    // Two grids of IFS are two columns and still one voice.
    assert_eq!(Family::of(&first.source), Some(Family::Ifs));
    let nine = "ifs_o1280".parse().unwrap();
    assert_eq!(Family::of(&nine), Family::of(&first.source));
    assert_ne!(
        Family::of(&GFS025.source.parse().unwrap()),
        Some(Family::Ifs)
    );
    // The experiment has no voice at all.
    assert_eq!(Family::of(&"aifs025".parse().unwrap()), None);
}

#[test]
fn real_files_have_everything_that_is_wanted() {
    let run: UtcSecond = RUN.parse().unwrap();
    let read = |lead_h: u32| {
        let bytes = fs::read(format!("{FIXTURES}fixtures/ifs{lead_h:03}.index")).unwrap();
        Listing::Ecmwf(Index::ecmwf(&bytes, None).unwrap())
    };
    for lead_h in [0, 72, 96] {
        let index = read(lead_h);
        for variable in &IFS025.variables {
            for periods in variable.wanted(lead_h) {
                let wish = wish_of(variable, None, periods);
                find(&IFS025, &index, &wish, run).unwrap();
            }
        }
    }
    let ground = &IFS025.surface;
    let periods = ground.wanted(0).concat();
    let variable = ground;
    let (range, _) = find(&IFS025, &read(0), &wish_of(variable, None, periods), run).unwrap();
    assert_eq!((range.offset, range.length), (0, 896_851));

    // The temperature at 600 hPa.
    let bytes = fs::read(format!("{FIXTURES}fixtures/ifs072.grib2")).unwrap();
    let mut aloft = IFS025.variables.iter().filter(|one| one.name == "t");
    let variable = aloft.nth(1).unwrap();
    let periods = variable.wanted(72).concat();
    let cut = cut(&bytes, area(), (&IFS025, variable, None), run, &periods).unwrap();
    let node = cut
        .nodes
        .iter()
        .position(|(_, place)| (place.lat, place.lon) == (42.5, 74.5));
    let value = f64::from(cut.excerpt.values()[node.unwrap()].unwrap());
    assert!((value - 256.022_354).abs() < 1e-4, "{value}");
}

#[test]
fn list_of_fields_is_that_of_the_specification() {
    let text = fs::read_to_string(format!("{FIXTURES}sources.yaml")).unwrap();
    let all: serde_json::Value = serde_saphyr::from_str(&text).unwrap();
    let sources = all["sources"].as_array().unwrap();
    let ours = sources.iter().find(|one| one["id"] == "ifs025").unwrap();
    let (near, aloft) = IFS025.variables.split_at(12);
    let names = |all: &[Variable]| -> Vec<_> { all.iter().map(|one| one.name).collect() };
    assert_eq!(ours["surface"], serde_json::json!(names(near)));
    assert_eq!(ours["static"], serde_json::json!([IFS025.surface.name]));
    assert_eq!(
        ours["pressure_hpa"],
        serde_json::json!(IFS_COLUMN.levels_hpa)
    );
    let levels = IFS_COLUMN.levels_hpa.iter();
    for (all, level) in aloft.chunks(5).zip(levels) {
        assert_eq!(ours["pressure"], serde_json::json!(names(all)));
        let level = Level::PressureHpa(*level);
        assert!(all.iter().all(|one| one.level() == level));
    }
    assert_eq!(aloft.len(), 5 * IFS_COLUMN.levels_hpa.len());
    let leads = serde_json::json!([[0, LAST_LEAD_H, IFS025.step_h]]);
    assert_eq!(ours["surface_leads"], leads);
    assert_eq!(ours["pressure_leads"], leads);
    assert_eq!(ours["provider"], IFS025.provider);
    let path = ours["path"].as_str().unwrap();
    let path = path.replace("{D}", "20261229").replace("{H}", "00");
    let base = all["ecmwf_bases"][0].as_str().unwrap();
    let (file, index) = IFS025.paths(RUN.parse().unwrap(), 72, None);
    assert_eq!(
        format!("{}{file}", IFS025.bases[0]),
        format!("{base}{}", path.replace("{L}", "72"))
    );
    assert_eq!(index, file.replace(".grib2", ".index"));
    let limits = &all["provider_limits"]["ecmwf"];
    assert_eq!(limits["in_flight"], IN_FLIGHT);
    assert_eq!(limits["starts_per_second"], STARTS_PER_SECOND);
}
