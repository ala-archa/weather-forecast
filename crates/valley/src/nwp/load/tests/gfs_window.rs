//! GFS from the service that cuts its files to the area. `gfs_window/` has a real answer
//! of NOMADS and the values of the same fields in the whole file at AWS.

use ala::domain::{Family, HeightCorrection};

use super::super::super::grib::split_messages;
use super::super::super::{NOMADS, NOMADS_PAUSE, Statistic as Kind};
use super::super::window::read_window;
use super::*;

const REAL: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/nwp/load/tests/gfs_window/"
);
const LEAD_H: u32 = 72;

#[derive(Deserialize)]
struct Whole {
    fields: Vec<WholeField>,
}

#[derive(Deserialize)]
struct WholeField {
    name: String,
    level: String,
    statistic: String,
    start_h: u32,
    end_h: u32,
    packing_error: f64,
}

fn real() -> Vec<u8> {
    fs::read(format!("{REAL}nomads_f072.grib2")).unwrap()
}

fn real_run() -> UtcSecond {
    "2027-01-01T00:00:00Z".parse().unwrap()
}

/// Everything that is wanted from a file, with the surface.
fn wanted(lead_h: u32) -> Vec<(&'static Variable, Vec<Period>)> {
    let surface = Period {
        statistic: Kind::Instant,
        start_h: lead_h,
        end_h: lead_h,
    };
    let all = GFS025.variables.iter();
    let all = all.flat_map(|one| one.wanted(lead_h).into_iter().map(move |p| (one, p)));
    all.chain([(&GFS025.surface, vec![surface])]).collect()
}

fn read(body: &[u8]) -> Result<Option<Vec<Cut>>, FieldError> {
    read_window(
        (&GFS025, area()),
        body,
        (real_run(), LEAD_H),
        &wanted(LEAD_H),
    )
}

#[test]
fn real_window_has_the_values_of_the_whole_fields() {
    let whole = fs::read(format!("{REAL}s3.json")).unwrap();
    let whole: Whole = serde_json::from_slice(&whole).unwrap();
    let bytes = fs::read(format!("{REAL}s3.f32le")).unwrap();
    let values: Vec<f64> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|one| f32::from_le_bytes(*one).into())
        .collect();
    assert_eq!(values.len(), whole.fields.len() * NODES);

    let wanted = wanted(LEAD_H);
    let cuts = read(&real()).unwrap().unwrap();
    // 11 usual ones with one more sum, five at each of 8 levels, and the surface.
    assert_eq!((cuts.len(), wanted.len()), (53, 53));
    let mut differing = 0;
    for ((variable, _), cut) in wanted.iter().zip(&cuts) {
        let key = variable.noaa_key(None, real_run(), cut.period);
        let statistic = match cut.period.statistic {
            Kind::Instant => "instant",
            Kind::Sum => "accum",
            _ => "avg",
        };
        let place = whole.fields.iter().position(|one| {
            (&one.name, &one.level) == (&key.parameter, &key.level)
                && (one.start_h, one.end_h) == (cut.period.start_h, cut.period.end_h)
                && one.statistic == statistic
        });
        let place = place.unwrap();
        let (error, expected) = (
            whole.fields[place].packing_error,
            &values[place * NODES..][..NODES],
        );
        let window: Vec<f64> = cut
            .excerpt
            .values()
            .iter()
            .map(|one| one.unwrap().into())
            .collect();
        let worst = |rows: &mut dyn Iterator<Item = &[f64]>| {
            let pairs = rows.flatten().zip(expected);
            pairs
                .map(|(one, other)| (one - other).abs())
                .fold(0.0, f64::max)
        };
        // The service unpacks and packs again with the same steps.
        let found = worst(&mut window.chunks(15));
        assert!(found <= 0.1 * error, "{variable}: {found} of {error}");
        // Most fields differ much more when the rows are in the wrong order.
        differing += usize::from(worst(&mut window.chunks(15).rev()) > 2.0 * error);
        let own = cut.excerpt.packing_error();
        if cut.period.statistic == Kind::Mean {
            // It was dark, and a constant has no step.
            assert!(window.iter().all(|one| *one == 0.0) && own < error);
        } else {
            // The steps are the same, the rounding of the smallest value is not.
            assert!(
                (own / error - 1.0).abs() < 0.05,
                "{variable}: {own} {error}"
            );
        }
    }
    assert!(differing > 48, "{differing}");

    let nodes = &cuts[0].nodes;
    let corner = |index: usize| (nodes[index].0, nodes[index].1.lat, nodes[index].1.lon);
    // The indexes are those of the whole grid, 183 rows below the pole.
    assert_eq!(corner(0), (183 * 1440 + 291, 44.25, 72.75));
    assert_eq!(corner(NODES - 1), (197 * 1440 + 305, 40.75, 76.25));
}

/// Position of a section inside of a message, counted from 1 as in the documents of WMO.
fn octet(message: &[u8], section: u8, octet: usize) -> usize {
    let mut at = 16;
    while message[at + 4] != section {
        at += u32::from_be_bytes(message[at..at + 4].try_into().unwrap()) as usize;
    }
    at + octet - 1
}

#[test]
fn whatever_is_wrong_with_a_window_refuses_all_of_it() {
    let real = real();
    let messages: Vec<Vec<u8>> = split_messages(&real)
        .unwrap()
        .into_iter()
        .map(<[u8]>::to_vec)
        .collect();
    assert_eq!(messages.len(), 64);
    let is_temperature = |one: &[u8]| {
        one[octet(one, 4, 10)..][..2] == [0, 0]
            && one[octet(one, 4, 23)] == 103
            && one[octet(one, 4, 28)] == 2
    };
    let place = messages.iter().position(|one| is_temperature(one)).unwrap();
    let reason = |body: &[u8]| match read(body) {
        Err(error) => error.to_string(),
        Ok(found) => panic!("{}", found.is_some()),
    };
    let changed = |section, number, bytes: &[u8]| {
        let mut all = messages.clone();
        let at = octet(&all[place], section, number);
        all[place][at..at + bytes.len()].copy_from_slice(bytes);
        reason(&all.concat())
    };
    let coordinate = |degrees: u32| degrees.to_be_bytes();
    for (what, found) in [
        ("TMP is absent", changed(1, 7, &[98])),
        ("another run", changed(1, 16, &[2])),
        ("another run", changed(1, 17, &[6])),
        ("another end", changed(4, 22, &[71])),
        // One more column to the east, and one more row to the south.
        ("another window", {
            let mut all = messages.clone();
            for (number, lon) in [(51, 73_000_000), (60, 76_500_000)] {
                let at = octet(&all[place], 3, number);
                all[place][at..at + 4].copy_from_slice(&coordinate(lon));
            }
            reason(&all.concat())
        }),
        ("another window", {
            let mut all = messages.clone();
            for (number, lat) in [(47, 40_500_000), (56, 44_000_000)] {
                let at = octet(&all[place], 3, number);
                all[place][at..at + 4].copy_from_slice(&coordinate(lat));
            }
            reason(&all.concat())
        }),
        ("corners", changed(3, 72, &[0])),
        ("TMP is absent", changed(3, 15, &[1])),
        ("TMP is absent", changed(4, 11, &[6])),
        ("is not known", changed(4, 11, &[200])),
        ("TMP is absent", changed(4, 28, &[3])),
        ("TMP is absent", changed(4, 23, &[1])),
        ("too short", changed(4, 9, &[12])),
        // 10 K more than any place of the Earth has.
        ("is not possible", changed(5, 12, &50_000_f32.to_be_bytes())),
    ] {
        assert!(found.contains(what), "{what}: {found}");
    }

    let mut all = messages.clone();
    all.remove(place);
    assert!(reason(&all.concat()).contains("TMP is absent"));
    for level in [400, 750] {
        let mut all = messages.clone();
        let aloft = format!("SPFH at {level} hPa is absent");
        all.retain(|one| {
            let pressure = u32::from_be_bytes(one[octet(one, 4, 25)..][..4].try_into().unwrap());
            one[octet(one, 4, 10)..][..2] != [1, 0]
                || one[octet(one, 4, 23)] != 100
                || pressure != level * 100
        });
        assert_eq!(all.len(), 63);
        assert!(reason(&all.concat()).contains(&aloft));
    }

    // A repeat is the rule in the first hours, but it has to be the same.
    let mut all = messages.clone();
    all.push(messages[place].clone());
    assert!(read(&all.concat()).unwrap().is_some());
    let at = octet(&messages[place], 5, 12);
    all[64][at + 1] ^= 1;
    assert!(reason(&all.concat()).contains("twice"));

    for length in [3, 20, real.len() - 1] {
        assert!(read(&real[..length]).is_err(), "{length}");
    }
    assert!(read(&[&real[..], b"\n"].concat()).is_err());
    assert!(read(&messages[place].repeat(201)).is_err());
    assert!(read(b"").is_err());
}

#[test]
fn page_instead_of_the_fields_is_an_error_or_an_absent_file() {
    let absent = b"<!DOCTYPE html><html><head><title>data file is not present; /common/gfs</title>";
    assert!(matches!(read(absent), Ok(None)));
    let page = "<html><body>\x1b[31m<h1>Too many\n hits</h1>\u{202e}</body></html>";
    let Err(error) = read(page.as_bytes()) else {
        panic!("a page is not a window")
    };
    assert_eq!(
        error.to_string(),
        "a page comes instead of the fields: [31m Too many hits".replace("[31m ", "[31m")
    );
    let Err(error) = read("long ".repeat(1000).as_bytes()) else {
        panic!("a page is not a window")
    };
    assert!(error.to_string().len() < 200);
}

fn windows(stand: &Stand, leads: std::ops::Range<u32>) {
    for lead_h in leads {
        stand.site().publish_window(0, lead_h, &messages(lead_h));
    }
}

fn load_windows(stand: &Stand, last_lead_h: u32) -> Result<Report, LoadError> {
    let loader = stand.loader_of(Arc::new(now), last_lead_h, Loader::by_window);
    assert!(loader.is_window());
    block_on(loader.load(RUN.parse().unwrap()))
}

#[test]
fn windows_become_the_same_records_as_the_whole_files() {
    let (whole, cut) = (Stand::new("window-not", 8), Stand::empty("window", &GFS025));
    windows(&cut, 0..8);
    assert!(whole.load(7).is_complete());
    let report = load_windows(&cut, 7).unwrap();
    assert!(report.is_complete(), "{report:?}");
    // The surface and one question about each lead.
    let asked = std::mem::take(&mut cut.site().asked);
    assert_eq!(asked.len(), 1 + 8);
    assert!(asked[0].contains("&var_HGT=on&lev_surface=on&subregion"));
    // The levels are taken every third hour only.
    assert!(asked[2].contains(".f001&") && !asked[2].contains("SPFH"));
    assert!(asked[4].contains(".f003&") && asked[4].contains("&var_SPFH=on"));
    assert!(asked[4].contains("dir=%2Fgfs.20261229%2F00%2Fatmos&"));

    let sorted = |stand: &Stand| {
        let mut all = stand.fields(RUN);
        all.sort_by_key(|one| format!("{:?}", one.record.key));
        all
    };
    let (whole_ones, cut_ones) = (sorted(&whole), sorted(&cut));
    assert_eq!(whole_ones.len(), cut_ones.len());
    for (one, other) in whole_ones.iter().zip(&cut_ones) {
        let (one, other) = (&one.record, &other.record);
        // The source, the access, the grid and the nodes among them.
        assert_eq!(one.key, other.key);
        assert_eq!((one.geometry, one.unit), (other.geometry, other.unit));
        assert_eq!(whole.excerpt(one).values(), cut.excerpt(other).values());
        assert_eq!((&*one.parser, &*other.parser), ("gfs-1", "gfs-window-1"));
        assert!(other.uri.contains("?dir=%2Fgfs.20261229"), "{}", other.uri);
        assert_eq!(other.uri.matches("&var_").count(), 1);
        assert_eq!(other.uri.matches("&lev_").count(), 1);
        assert_eq!(Family::of(&other.key.source), Some(Family::Gfs));
        assert_eq!(other.first_seen, other.received_at);
    }
    // A constant tells no step, a sum has that of the whole fields.
    let sum = cut.field("APCP", over(0, 7, Statistic::Sum));
    assert_eq!(cut.excerpt(&sum).packing_error(), 1.0 / 32.0);

    // Nothing is asked again, by either way.
    let run = RUN.parse().unwrap();
    for set_up in [|loader| loader, Loader::by_window] {
        let loader = cut.loader_of(Arc::new(now), 7, set_up);
        assert_eq!(block_on(loader.plan(run)).unwrap(), Some(Plan::default()));
    }
    assert!(cut.site().asked.is_empty());
}

#[test]
fn whole_files_give_what_the_windows_have_not() {
    let stand = Stand::new("window-mixed", 6);
    windows(&stand, 0..6);
    let page = b"<html>Service is down</html>".to_vec();
    stand.site().page = Some((".f003&", page));
    let report = load_windows(&stand, 5).unwrap();
    assert!(report.is_of_host() && !report.is_complete());
    let [failure] = &report.failures[..] else {
        panic!("{report:?}");
    };
    assert_eq!((failure.lead_h, &*failure.field), (3, "window"));
    assert!(failure.reason.contains("Service is down"), "{failure:?}");

    stand.site().asked.clear();
    let report = stand.load(5);
    assert!(report.is_complete(), "{report:?}");
    assert_eq!(report.new, USUAL + PROFILE);
    assert!(stand.site().asked.iter().all(|path| path.contains(".f003")));
    let fields = stand.fields(RUN);
    let first = &fields[0].record;
    assert!(
        fields
            .iter()
            .all(|one| one.record.geometry == first.geometry)
    );
    assert!(fields.iter().all(|one| one.revision == 1));
    let parsers: BTreeSet<&str> = fields.iter().map(|one| &*one.record.parser).collect();
    assert_eq!(parsers, ["gfs-1", "gfs-window-1"].into());
}

#[test]
fn damaged_window_keeps_nothing_of_its_lead() {
    type Change = fn(&mut Vec<Message>);
    let changes: [(&str, Change); 5] = [
        ("lack", |all| all.retain(|one| one.name != "DPT")),
        ("centre", |all| all[5].centre = 98),
        ("nodes", |all| all[5].west = 250_000),
        ("value", |all| all[4].value = 900.0),
        ("member", |all| all[5].member = Some(3)),
    ];
    for (what, change) in changes {
        let stand = Stand::empty(&format!("window-{what}"), &GFS025);
        windows(&stand, 0..2);
        let mut all = messages(1);
        change(&mut all);
        stand.site().publish_window(0, 1, &all);
        let report = load_windows(&stand, 1).unwrap();
        assert!(report.is_broken && report.failures.len() == 1, "{what}");
        assert_eq!((report.new, report.rejected), (FIRST, 0), "{what}");
    }
}

#[test]
fn every_refusal_of_the_service_is_told_apart() {
    for (status, is_early) in [
        ("404 Not Found", true),
        ("403 Forbidden", false),
        ("429 Too Many Requests", false),
        ("500 Internal Server Error", false),
        ("503 Service Unavailable", false),
        ("302 Found", false),
    ] {
        let name = format!("window-{}", &status[..3]);
        let stand = Stand::empty(&name, &GFS025);
        windows(&stand, 0..3);
        assert!(load_windows(&stand, 0).unwrap().is_complete());
        stand.site().broken = Some((".f001", status));
        stand.site().asked.clear();
        let report = load_windows(&stand, 2).unwrap();
        assert!(
            !report.is_complete() && report.new == usize::from(status.starts_with("302")) * USUAL
        );
        assert_eq!(!report.unpublished_from.is_empty(), is_early, "{status}");
        let asked = stand.site().asked.len();
        // A lead that failed for good says nothing about the next one, all the others stop.
        assert!(asked <= 4, "{status}: {asked}");

        // A new surface is as little known then, and it ends the load in the same way.
        let stand = Stand::empty(&format!("{name}-new"), &GFS025);
        stand.site().broken = Some((".f000", status));
        let error = load_windows(&stand, 2).unwrap_err();
        assert_eq!(matches!(error, LoadError::Unpublished), is_early, "{error}");
    }
    // An answer of any size is not read.
    let stand = Stand::empty("window-large", &GFS025);
    windows(&stand, 0..2);
    stand.site().page = Some((".f001", vec![b'G'; 300_000]));
    let report = load_windows(&stand, 1).unwrap();
    assert!(report.failures[0].reason.contains("larger"), "{report:?}");
}

#[test]
fn old_run_is_not_asked_for() {
    let stand = Stand::empty("window-age", &GFS025);
    let later = || UtcInstant::from_unix(NOW + 5 * 24 * 3600, 0).ok();
    let loader = stand.loader_of(Arc::new(later), 0, Loader::by_window);
    let error = block_on(loader.load(RUN.parse().unwrap())).unwrap_err();
    assert!(error.is_of_host(), "{error}");
    assert!(stand.site().asked.is_empty());
}

/// Packing anew changes the last digit of a height, and that is not another surface.
#[test]
fn rounding_starts_no_new_series() {
    let stand = Stand::new("window-series", 1);
    stand.load(0);
    let known = stand.fields(RUN)[0].record.geometry;
    let loader = stand.loader_of(Arc::new(now), 0, Loader::by_window);
    let moved = |metres: f64| {
        let old = stand.catalog().geometry(known).unwrap();
        let mut nodes = old.nodes().to_vec();
        nodes[7].surface_m = nodes[7].surface_m.map(|one| one + metres);
        let new = Geometry::new(nodes, HeightCorrection::None).unwrap();
        loader.familiar(new, 0.08).unwrap().id() == known
    };
    assert!(moved(0.000_25) && moved(-0.07));
    assert!(!moved(0.1));
}

#[test]
fn service_is_asked_slowly_and_counted_apart() {
    assert!(NOMADS_PAUSE >= Duration::from_secs(10));
    let stand = Stand::empty("window-traffic", &GFS025);
    windows(&stand, 0..2);
    // Much shorter than the real one: the downloader of the tests waits no longer.
    let pause = Duration::from_millis(35);
    let provider = Provider::patient(NOMADS, Channel::Nwp, pause);
    let loader = stand.loader_of(Arc::new(now), 1, |mut loader| {
        loader.route.provider = Arc::new(provider);
        loader.by_window()
    });
    let started = std::time::Instant::now();
    let report = block_on(loader.load(RUN.parse().unwrap())).unwrap();
    assert!(report.is_complete(), "{report:?}");
    // Three questions with two pauses between them.
    assert!(started.elapsed() >= 2 * pause);
    let query = |path: &String| path.split_once('?').unwrap().1.to_owned();
    let queries: Vec<String> = stand.site().asked.iter().map(query).collect();
    let site = stand.site();
    let bytes = queries.iter().map(|one| site.window(one).unwrap().len());
    let bytes: usize = bytes.sum();
    let since = UtcInstant::from_unix(NOW - 1, 0).unwrap();
    let traffic = loader.route.downloader.traffic();
    assert_eq!(traffic.spent_since(NOMADS, since).unwrap(), bytes as u64);
    assert_eq!(traffic.spent_since("aws_noaa", since).unwrap(), 0);
}
