#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

use ala::config::load_valley;
use ala::domain::{Mode, UtcInstant, UtcSecond};
use ala::store::{Catalog, Channel, Limits, Purpose, Traffic};

use super::models::{MODELS, Model, Outcome, Shared, Source, WINDLESS, Watch, lanes};
use super::*;
use crate::download::{Downloader, Provider, Route};
use crate::nwp::emulator::{Stand, area, gefs, ifs, ifs_ens, messages};
use crate::nwp::{self, LAST_LEAD_H, Loader, Product, open_meteo, product};
use crate::stations::emulator::Emulator;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
/// 2026-12-29T00:00:00Z, the first run of all emulators.
const RUN: i64 = 1_798_502_400;
const HOUR: i64 = 3600;
const LARGE: Limits = Limits {
    all: 50_000_000_000,
    nwp: 42_000_000_000,
    service: 2_500_000_000,
};

fn time(unix: i64) -> UtcSecond {
    UtcSecond::from_unix(unix).unwrap()
}

fn model(source: &str) -> &'static Model {
    MODELS.iter().find(|one| one.source == source).unwrap()
}

/// A valley server that has only its loading.
struct Valley {
    clock: Arc<AtomicI64>,
    now: Now,
    shared: Arc<Shared>,
}

impl Valley {
    fn new(root: &Path, limits: Limits, models: &[&str]) -> Self {
        let clock = Arc::new(AtomicI64::new(RUN));
        let shown = Arc::clone(&clock);
        let now: Now =
            Arc::new(move || UtcInstant::from_unix(shown.load(Ordering::SeqCst), 0).ok());
        let traffic = Traffic::open(root, limits, now().unwrap()).unwrap();
        let for_downloads = Arc::clone(&now);
        let downloader = Downloader::plain(traffic, 800_000_000, move || for_downloads());
        let shared = Arc::new(Shared {
            models: models.iter().map(|one| model(one)).collect(),
            downloader: Arc::new(downloader),
            now: Arc::clone(&now),
            root: root.to_owned(),
            min_free_bytes: 0,
            nwp_bps: 32_000_000,
            complete: Mutex::default(),
        });
        Self { clock, now, shared }
    }

    fn at(&self, minutes: i64) {
        self.clock.store(RUN + minutes * 60, Ordering::SeqCst);
    }

    fn route(&self, base: &Url, starts_per_second: u32) -> Route {
        Route {
            downloader: Arc::clone(&self.shared.downloader),
            provider: Arc::new(Provider::new("test", Channel::Nwp, 4, starts_per_second)),
            base: base.clone(),
        }
    }

    fn source(&self, product: &'static Product, hosts: &[Route], last_lead_h: u32) -> Watch {
        let root = &self.shared.root;
        let loaders = hosts.iter().map(|route| {
            let store = SnapshotStore::open(root, Mode::Shadow).unwrap();
            let catalog = Catalog::open(root, Mode::Shadow).unwrap();
            let now = Arc::clone(&self.now);
            let loader = Loader::new(
                route.clone(),
                (product, area()),
                last_lead_h,
                store,
                catalog,
                now,
            );
            Arc::new(loader.unwrap())
        });
        Watch::new(model(product.source), Source::Grib(loaders.collect()))
    }

    /// GFS from the service with the windows and then from the host with the whole files.
    fn windows(&self, service: &Stand, files: &Stand, last_lead_h: u32) -> Watch {
        let gfs025 = product("gfs025").unwrap();
        let loader = |stand: &Stand| {
            let root = &self.shared.root;
            let store = SnapshotStore::open(root, Mode::Shadow).unwrap();
            let catalog = Catalog::open(root, Mode::Shadow).unwrap();
            let (route, now) = (self.route(&stand.host, 100_000), Arc::clone(&self.now));
            Loader::new(route, (gfs025, area()), last_lead_h, store, catalog, now).unwrap()
        };
        let hosts = vec![
            Arc::new(loader(service).by_window()),
            Arc::new(loader(files)),
        ];
        Watch::new(model("gfs025"), Source::Grib(hosts))
    }

    fn lane(&self, watches: Vec<Watch>) -> models::Lane {
        models::Lane {
            watches,
            shared: Arc::clone(&self.shared),
            settled: BTreeMap::new(),
        }
    }

    fn complete(&self, source: &str) -> Option<i64> {
        let complete = self.shared.complete.lock().unwrap();
        complete.get(source).map(|run| run.unix())
    }

    fn set_complete(&self, source: &'static str, run: i64) {
        let mut complete = self.shared.complete.lock().unwrap();
        complete.insert(source, time(run));
    }
}

/// Those of the repository.
fn settings() -> Loaded<ValleySettings> {
    let config = |name: &str| format!("{ROOT}/config/weather-forecast-{name}.yaml");
    load_valley(Path::new(&config("project")), Path::new(&config("valley"))).unwrap()
}

fn block_on<T>(work: impl Future<Output = T>) -> T {
    let runtime = runtime::Builder::new_current_thread().enable_all().build();
    runtime.unwrap().block_on(work)
}

fn step(lane: &mut models::Lane) -> Option<(&'static str, Outcome)> {
    block_on(lane.step())
}

fn gfs(name: &str) -> Stand {
    Stand::empty(&format!("schedule-{name}"), product("gfs025").unwrap())
}

fn asked(stand: &Stand) -> Vec<String> {
    std::mem::take(&mut stand.site().asked)
}

#[test]
fn timetable_is_that_of_the_specification() {
    let file = format!("{ROOT}/doc/ala-archa-rust-spec-v1.0/nwp/sources.yaml");
    let text = std::fs::read_to_string(file).unwrap();
    let all: serde_json::Value = serde_saphyr::from_str(&text).unwrap();
    let sources = all["sources"].as_array().unwrap();
    assert_eq!(sources.len(), MODELS.len());
    for one in sources {
        let ours = model(one["id"].as_str().unwrap());
        // The first run of a day and then every period.
        let hours = one["run_hours"].as_array().unwrap();
        let after = one["first_poll_minutes"].as_i64().unwrap();
        for hour in 0..24 {
            let run = RUN + hour * HOUR;
            let is_run = hours.contains(&hour.into());
            let at = |unix: i64| ours.newest(time(unix).into()).unwrap().unix();
            assert_eq!(at(run + after * 60) == run, is_run, "{}", ours.source);
            assert!(at(run + after * 60 - 1) < run);
        }
    }
    // Without the wind only the last portion differs.
    for model in &WINDLESS {
        let usual = self::model(model.source);
        let times = |one: &Model| {
            let at = |hour: i64| one.newest(time(RUN + hour * HOUR).into()).unwrap();
            (0..24).map(at).collect::<Vec<_>>()
        };
        assert_eq!(times(model), times(usual));
        let [first, last] = model.portions else {
            panic!("{}", model.source);
        };
        assert_eq!(first.fields, usual.portions[0].fields);
        assert_eq!(first.bytes, usual.portions[0].bytes);
        let mut fields = last.fields.to_vec();
        fields.extend(product(model.source).unwrap().winds);
        let usual: BTreeSet<_> = usual.portions[1].fields.iter().collect();
        assert!(fields.iter().collect::<BTreeSet<_>>() == usual && fields.len() == usual.len());
        assert_eq!(last.rank, 3);
    }
    // Every field belongs to one portion, or a load would forget it.
    for model in &MODELS {
        let mut fields: Vec<&str> = model
            .portions
            .iter()
            .flat_map(|one| one.fields)
            .copied()
            .collect();
        if fields.is_empty() {
            assert_eq!(model.portions.len(), 1);
            continue;
        }
        fields.sort_unstable();
        let wanted: BTreeSet<&str> = match product(model.source) {
            Some(product) => product.variables.iter().map(|one| one.name).collect(),
            None => nwp::icon::names().collect(),
        };
        assert!(wanted.into_iter().eq(fields), "{}", model.source);
        assert!(model.portions.iter().is_sorted_by_key(|one| one.rank));
        assert!(model.portions.len() <= 2);
    }
}

#[test]
fn run_is_polled_until_it_is_whole_and_then_left_alone() {
    let stand = gfs("whole");
    for lead_h in 0..2 {
        stand.site().publish(0, lead_h, &messages(lead_h));
    }
    let valley = Valley::new(&stand.dir, LARGE, &["gfs025"]);
    let route = valley.route(&stand.host, 100_000);
    let product = product("gfs025").unwrap();
    let mut lane = valley.lane(vec![valley.source(product, &[route], 2)]);
    valley.set_complete("gfs025", RUN - 6 * HOUR);
    valley.at(214);
    assert!(step(&mut lane).is_none() && asked(&stand).is_empty());

    valley.at(215);
    let (_, first) = step(&mut lane).unwrap();
    assert!(
        first.is_early && !first.is_complete && first.new > 0,
        "{first:?}"
    );
    assert_eq!(first.problem, None);
    // A quarter of an hour, a tenth more or less.
    valley.at(215 + 13);
    assert!(step(&mut lane).is_none());
    stand.site().publish(0, 2, &messages(2));
    asked(&stand);
    valley.at(215 + 17);
    let (_, second) = step(&mut lane).unwrap();
    assert!(second.is_complete, "{second:?}");
    assert!(asked(&stand).iter().all(|path| path.contains(".f002")));
    assert_eq!(valley.complete("gfs025"), Some(RUN));
    valley.at(360 + 214);
    assert!(step(&mut lane).is_none() && asked(&stand).is_empty());

    // Nothing of the next run is there, and nothing is asked about the last one.
    valley.at(360 + 215);
    let (_, next) = step(&mut lane).unwrap();
    assert!(next.is_early && next.new == 0, "{next:?}");
    let paths = asked(&stand);
    assert!(
        !paths.is_empty() && paths.iter().all(|path| path.contains("t06z")),
        "{paths:?}"
    );
}

#[test]
fn earlier_run_is_loaded_while_the_newest_is_absent() {
    let stand = gfs("earlier");
    stand.site().publish(0, 0, &messages(0));
    let product = product("gfs025").unwrap();
    {
        let valley = Valley::new(&stand.dir, LARGE, &["gfs025"]);
        let route = valley.route(&stand.host, 100_000);
        let mut lane = valley.lane(vec![valley.source(product, &[route], 0)]);
        valley.at(360 + 220);
        let (_, outcome) = step(&mut lane).unwrap();
        assert!(outcome.is_early, "{outcome:?}");
        assert_eq!(valley.complete("gfs025"), Some(RUN));
    }
    // After a restart what is here is found without a question.
    asked(&stand);
    let valley = Valley::new(&stand.dir, LARGE, &["gfs025"]);
    let route = valley.route(&stand.host, 100_000);
    let mut lane = valley.lane(vec![valley.source(product, &[route], 0)]);
    valley.at(220);
    assert!(step(&mut lane).unwrap().1.is_complete);
    assert!(asked(&stand).is_empty());
}

#[test]
fn useless_polls_become_rare() {
    let stand = gfs("vain");
    let mut all = messages(0);
    all.retain(|one| !one.is("VIS"));
    stand.site().publish(0, 0, &all);
    let valley = Valley::new(&stand.dir, LARGE, &["gfs025"]);
    let route = valley.route(&stand.host, 100_000);
    let product = product("gfs025").unwrap();
    let mut lane = valley.lane(vec![valley.source(product, &[route], 0)]);
    let mut polls = Vec::new();
    for minute in 215..215 + 360 {
        valley.at(minute);
        if let Some((_, outcome)) = step(&mut lane) {
            assert!(outcome.problem.unwrap().contains("VIS"));
            polls.push(minute - 215);
        }
    }
    // After 0, 15, 15, 30, 60, 120 and 120 minutes.
    assert!((5..=8).contains(&polls.len()), "{polls:?}");
    assert!(polls[1] <= 17 && polls[polls.len() - 1] > 200, "{polls:?}");
}

#[test]
fn run_that_is_too_slow_gives_way_to_the_next() {
    let stand = gfs("slow");
    for lead_h in 0..9 {
        stand.site().publish(0, lead_h, &messages(lead_h));
    }
    let valley = Valley::new(&stand.dir, LARGE, &["gfs025"]);
    // It takes two seconds.
    let route = valley.route(&stand.host, 130);
    let product = product("gfs025").unwrap();
    let mut lane = valley.lane(vec![valley.source(product, &[route], 8)]);
    let next = RUN + (360 + 215) * 60;
    valley.clock.store(next - 1, Ordering::SeqCst);
    let (_, outcome) = step(&mut lane).unwrap();
    assert!(outcome.problem.unwrap().contains("before the next run"));
    valley.clock.store(next, Ordering::SeqCst);
    asked(&stand);
    step(&mut lane).unwrap();
    assert!(asked(&stand)[0].contains("t06z"));
}

#[test]
fn full_disk_stops_the_models() {
    let stand = gfs("disk");
    let mut valley = Valley::new(&stand.dir, LARGE, &["gfs025"]);
    Arc::get_mut(&mut valley.shared).unwrap().min_free_bytes = u64::MAX;
    let route = valley.route(&stand.host, 100_000);
    let product = product("gfs025").unwrap();
    let mut lane = valley.lane(vec![valley.source(product, &[route], 0)]);
    valley.at(215);
    let (_, outcome) = step(&mut lane).unwrap();
    assert!(outcome.problem.unwrap().contains("space"));
    assert!(asked(&stand).is_empty());
}

fn publish_ifs(stand: &Stand, lead_h: u32, is_reversed: bool) {
    let mut all = ifs::messages(lead_h);
    if is_reversed {
        all.reverse();
    }
    ifs::publish_of(product("ifs025").unwrap(), stand, 0, lead_h, &all);
}

/// The copies hold the fields in another order, so an offset of one is wrong in the other.
#[test]
fn mirror_gives_both_the_index_and_the_field() {
    let ifs025 = product("ifs025").unwrap();
    assert!(ifs025.bases[1].contains("ecmwf-open-data"));
    assert!(ifs025.bases[2].contains("ecmwf-forecasts"));
    for part in ["index", "grib2", "-3h-"] {
        let first = Stand::empty(&format!("schedule-first-{part}"), ifs025);
        let mirror = Stand::empty(&format!("schedule-mirror-{part}"), ifs025);
        for lead_h in [0, 3] {
            publish_ifs(&first, lead_h, false);
            publish_ifs(&mirror, lead_h, true);
        }
        first.site().broken = Some((part, "503 Service Unavailable"));
        let valley = Valley::new(&first.dir, LARGE, &["ifs025"]);
        let hosts = [&first, &mirror].map(|one| valley.route(&one.host, 100_000));
        let mut lane = valley.lane(vec![valley.source(ifs025, &hosts, 3)]);
        valley.at(360);
        let (_, outcome) = step(&mut lane).unwrap();
        assert!(outcome.is_complete, "{part}: {outcome:?}");
        let run = "2026-12-29T00:00:00Z";
        let fields = first.fields(run);
        let (of_first, of_mirror): (Vec<_>, Vec<_>) = fields
            .iter()
            .map(|one| &one.record.uri)
            .partition(|uri| uri.starts_with(first.host.as_str()));
        assert!(
            of_mirror
                .iter()
                .all(|uri| uri.starts_with(mirror.host.as_str()))
        );
        // What has come from the first one is not loaded twice.
        assert_eq!(of_first.is_empty(), part != "-3h-", "{part}");
        let paths = asked(&mirror);
        assert!(paths.iter().any(|path| path.ends_with(".index")));
        assert_eq!(
            paths.iter().any(|path| path.contains("-0h-")),
            part != "-3h-"
        );
    }
}

#[test]
fn absent_run_does_not_lead_to_the_mirror() {
    let ifs025 = product("ifs025").unwrap();
    let first = Stand::empty("schedule-absent", ifs025);
    let mirror = Stand::empty("schedule-absent-mirror", ifs025);
    let valley = Valley::new(&first.dir, LARGE, &["ifs025"]);
    let hosts = [&first, &mirror].map(|one| valley.route(&one.host, 100_000));
    let mut lane = valley.lane(vec![valley.source(ifs025, &hosts, 3)]);
    valley.at(360);
    assert!(step(&mut lane).unwrap().1.is_early);
    assert!(!asked(&first).is_empty() && asked(&mirror).is_empty());
}

#[test]
fn ensemble_waits_for_its_control() {
    let (ifs025, ens) = (product("ifs025").unwrap(), product("ifs_ens025").unwrap());
    let stand = Stand::empty("schedule-ens", ifs025);
    ifs::publish_of(ens, &stand, 0, 0, &ifs_ens::messages(1..=50, 0));
    let valley = Valley::new(&stand.dir, LARGE, &["ifs025", "ifs_ens025"]);
    let route = [valley.route(&stand.host, 100_000)];
    let watches = [ifs025, ens].map(|one| valley.source(one, &route, 0));
    let mut lane = valley.lane(watches.into());
    valley.at(425);
    let (source, outcome) = step(&mut lane).unwrap();
    assert!(source == "ifs025" && outcome.is_early);
    assert!(step(&mut lane).is_none());
    assert!(!asked(&stand).iter().any(|path| path.contains("enfo")));

    publish_ifs(&stand, 0, false);
    valley.at(425 + 17);
    for expected in ["ifs025", "ifs_ens025"] {
        let (source, outcome) = step(&mut lane).unwrap();
        assert_eq!(source, expected);
        assert!(outcome.is_complete, "{outcome:?}");
    }
    assert!(step(&mut lane).is_none());
}

/// The server was started when the provider had a later deterministic run already.
#[test]
fn ensemble_without_the_same_run_of_its_control_waits_for_the_next_one() {
    let (ifs025, ens) = (product("ifs025").unwrap(), product("ifs_ens025").unwrap());
    let stand = Stand::empty("schedule-ens-late", ifs025);
    let publish = |product, hour, lead_h, all: &[_]| {
        ifs::publish_of(product, &stand, hour, lead_h, all);
    };
    for lead_h in [0, 3] {
        publish(ens, 0, lead_h, &ifs_ens::messages(1..=50, lead_h));
        publish(ifs025, 6, lead_h, &ifs::messages(lead_h));
    }
    let valley = Valley::new(&stand.dir, LARGE, &["ifs025", "ifs_ens025"]);
    let route = [valley.route(&stand.host, 100_000)];
    let watches = [ifs025, ens].map(|one| valley.source(one, &route, 3));
    let mut lane = valley.lane(watches.into());
    let refused = |lane: &mut models::Lane| {
        let (source, outcome) = step(lane).unwrap();
        assert!(source == "ifs_ens025" && !outcome.is_complete);
        let problem = outcome.problem.unwrap();
        assert!(problem.contains("ifs025 of the same run"), "{problem}");
        let asked = asked(&stand);
        assert!(!asked.iter().any(|path| path.contains("enfo")), "{asked:?}");
    };
    valley.at(12 * 60 + 1);
    assert_eq!(step(&mut lane).unwrap().0, "ifs025");
    assert_eq!(valley.complete("ifs025"), Some(RUN + 6 * HOUR));
    refused(&mut lane);
    // Just before the next run, so its pause is the longest one.
    valley.at(18 * 60 - 1);
    refused(&mut lane);

    for lead_h in [0, 3] {
        publish(ens, 12, lead_h, &ifs_ens::messages(1..=50, lead_h));
        publish(ifs025, 12, lead_h, &ifs::messages(lead_h));
    }
    valley.at(12 * 60 + 425);
    for expected in ["ifs025", "ifs_ens025"] {
        let (source, outcome) = step(&mut lane).unwrap();
        assert_eq!(source, expected);
        assert!(outcome.is_complete, "{outcome:?}");
        assert_eq!(valley.complete(expected), Some(RUN + 12 * HOUR));
    }
}

/// J23: the settings alone stop the collection for the outings. What is there stays, and
/// later the runs of that time are not asked for any more.
#[test]
fn ensemble_is_switched_off_and_on_again() {
    let (ifs025, ens) = (product("ifs025").unwrap(), product("ifs_ens025").unwrap());
    let stand = Stand::empty("schedule-ens-off", ifs025);
    for hour in [0, 12] {
        for (product, messages) in [
            (ens, ifs_ens::messages(1..=50, 0)),
            (ifs025, ifs::messages(0)),
        ] {
            ifs::publish_of(product, &stand, hour, 0, &messages);
        }
    }
    let mut sources = settings().node.sources;
    sources.ifs025 = true;
    // A server that starts with these settings loads whatever is due.
    let mut work = |is_on: bool, minutes: i64| {
        sources.ifs_ens025 = is_on;
        let models = models::switched_on(&sources);
        let names: Vec<_> = models.iter().map(|one| one.source).collect();
        let valley = Valley::new(&stand.dir, LARGE, &names);
        let route = [valley.route(&stand.host, 100_000)];
        let watches = names.iter().map(|name| {
            let product = product(name).unwrap();
            valley.source(product, &route, 0)
        });
        let mut lane = valley.lane(watches.collect());
        valley.at(minutes);
        let mut done = Vec::new();
        while let Some((source, outcome)) = step(&mut lane) {
            assert!(outcome.is_complete, "{source}: {outcome:?}");
            done.push(source);
        }
        let asked = asked(&stand);
        assert_eq!(asked.iter().any(|path| path.contains("enfo")), is_on);
        done
    };
    let kept =
        || ["2026-12-29T00:00:00Z", "2026-12-29T12:00:00Z"].map(|run| fields_of(&stand, run));

    assert_eq!(work(true, 425), ["ifs025", "ifs_ens025"]);
    let first = kept();
    assert!(first[0] > 0 && first[1] == 0, "{first:?}");
    assert_eq!(work(false, 12 * 60 + 425), ["ifs025"]);
    assert_eq!(kept(), first);
    assert_eq!(work(true, 12 * 60 + 430), ["ifs025", "ifs_ens025"]);
    assert_eq!(kept(), [first[0]; 2]);
}

/// Number of the fields of the ensemble that are kept of a run.
fn fields_of(stand: &Stand, run: &str) -> usize {
    let source = "ifs_ens025".parse().unwrap();
    let fields = stand.catalog().loaded(&source, run.parse().unwrap());
    fields.unwrap().len()
}

/// A slow ensemble must not take the time of the deterministic run.
#[test]
fn slow_ensemble_gives_way_and_goes_on_later() {
    let (ifs025, ens) = (product("ifs025").unwrap(), product("ifs_ens025").unwrap());
    let stand = Stand::empty("schedule-way", ifs025);
    for lead_h in [0, 3] {
        ifs::publish_of(ens, &stand, 0, lead_h, &ifs_ens::messages(1..=50, lead_h));
        publish_ifs(&stand, lead_h, false);
    }
    let valley = Valley::new(&stand.dir, LARGE, &["ifs025", "ifs_ens025"]);
    let route = [valley.route(&stand.host, 130)];
    let watches = [ifs025, ens].map(|one| valley.source(one, &route, 3));
    let mut lane = valley.lane(watches.into());
    valley.at(425);
    assert_eq!(step(&mut lane).unwrap().0, "ifs025");
    let next = RUN + 12 * HOUR;
    valley.clock.store(next - 1, Ordering::SeqCst);
    let (source, outcome) = step(&mut lane).unwrap();
    assert!(
        source == "ifs_ens025" && !outcome.is_complete,
        "{outcome:?}"
    );
    valley.clock.store(next, Ordering::SeqCst);
    let (source, outcome) = step(&mut lane).unwrap();
    assert!(source == "ifs025" && outcome.is_early, "{outcome:?}");
    let (source, outcome) = step(&mut lane).unwrap();
    assert!(source == "ifs_ens025" && outcome.is_complete, "{outcome:?}");
    drop((lane, route, valley));

    // After a restart the control of an earlier run is still known to be here.
    let valley = Valley::new(&stand.dir, LARGE, &["ifs025", "ifs_ens025"]);
    let route = [valley.route(&stand.host, 100_000)];
    let watches = [ifs025, ens].map(|one| valley.source(one, &route, 3));
    let mut lane = valley.lane(watches.into());
    valley.at(12 * 60 + 1);
    let steps = [(); 2].map(|()| step(&mut lane).unwrap());
    assert!(steps[0].0 == "ifs025" && steps[0].1.is_early);
    assert!(steps[1].0 == "ifs_ens025" && steps[1].1.is_complete);
}

/// All members keep the sums of precipitation, the other fields come when there is place.
#[test]
fn short_budget_leaves_out_fields_of_all_members() {
    let gefs025 = product("gefs025").unwrap();
    let stand = Stand::empty("schedule-short", gefs025);
    for member in 0..31 {
        for lead_h in [0, 3] {
            gefs::publish(&stand, member, lead_h, &gefs::messages(member, lead_h, 1.0));
        }
    }
    let run = "2026-12-29T00:00:00Z";
    let load = |nwp: u64| {
        let limits = Limits {
            nwp,
            service: 100_000_000,
            ..LARGE
        };
        let valley = Valley::new(&stand.dir, limits, &["gefs025", "gfs025", "ifs_ens025"]);
        for source in ["gfs025", "ifs_ens025"] {
            valley.set_complete(model(source).source, RUN);
        }
        let route = valley.route(&stand.host, 100_000);
        let mut lane = valley.lane(vec![valley.source(gefs025, &[route], 3)]);
        valley.at(425);
        let (_, outcome) = step(&mut lane).unwrap();
        // Bytes leave the window, so another attempt is worth it.
        valley.at(425 + 17);
        assert_eq!(step(&mut lane).is_none(), outcome.is_complete);
        outcome
    };
    let names = || -> BTreeSet<String> {
        let fields = stand.fields(run).into_iter();
        fields.map(|one| one.record.key.variable).collect()
    };
    // Four runs of GFS have to come within a day.
    let nothing = load(7_000_000_000);
    let problem = nothing.problem.unwrap();
    assert!(problem.contains("APCP, TMP, UGRD"), "{problem}");
    assert!(names().is_empty());
    // One run of the sums is 0.66 GB, the other fields give way to the next sums too.
    let sums = load(8_500_000_000);
    let problem = sums.problem.unwrap();
    assert!(problem.ends_with("for TMP, UGRD, VGRD"), "{problem}");
    assert_eq!(sums.new, 31);
    // The surface of the model is needed to read any field.
    assert_eq!(names(), ["APCP", "HGT"].map(str::to_owned).into());
    let rest = load(20_000_000_000);
    assert!(rest.is_complete, "{rest:?}");
    assert_eq!(rest.new, 31 * (3 + 3));
}

/// Days of loading by the plan, every run comes in ten parts within 40 minutes. Tells how
/// many portions of a rank were taken and refused on the last two days.
fn simulate(nwp: u64, models: &[&'static Model]) -> BTreeMap<u8, (u32, u32)> {
    // Two tests take the same budget at the same time.
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let dir = format!("valley-budget-{count}-{}", std::process::id());
    let dir = std::env::temp_dir().join(dir);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let limits = Limits { nwp, ..LARGE };
    let mut valley = Valley::new(&dir, limits, &[]);
    Arc::get_mut(&mut valley.shared).unwrap().models = models.to_vec();
    let mut coming: Vec<(i64, &str, u64)> = Vec::new();
    let mut counts: BTreeMap<u8, (u32, u32)> = BTreeMap::new();
    let mut last: BTreeMap<&str, UtcSecond> = BTreeMap::new();
    for minute in (0..4 * 24 * 60).step_by(5) {
        valley.at(minute);
        let now = (valley.now)().unwrap();
        coming.retain(|&(at, source, bytes)| {
            if at > minute {
                return true;
            }
            let mut traffic = valley.shared.downloader.traffic();
            let lease = traffic.reserve(now, source, Channel::Nwp, Purpose::Data, bytes);
            let Ok(lease) = lease else {
                panic!("{source} has no place at {minute}");
            };
            traffic.settle(&lease, Some(now), bytes).unwrap();
            false
        });
        for model in models {
            let run = model.newest(now).unwrap();
            if last.insert(model.source, run) == Some(run) {
                continue;
            }
            let mut taken = 0;
            for portion in model.portions {
                let bytes = taken + portion.bytes;
                let fits = valley.shared.fits(now, model.source, portion.rank, bytes);
                let fits = portion.rank == 0 || fits.unwrap();
                if fits {
                    taken = bytes;
                }
                if minute >= 2 * 24 * 60 {
                    let count = counts.entry(portion.rank).or_default();
                    if fits { count.0 += 1 } else { count.1 += 1 }
                }
            }
            coming.extend((0..10).map(|part| (minute + 4 * part, model.source, taken / 10)));
            valley.set_complete(model.source, run.unix());
        }
    }
    drop(valley);
    std::fs::remove_dir_all(&dir).unwrap();
    counts
}

#[test]
fn budget_is_given_up_from_the_least_important_side() {
    // The working limits have place for everything.
    let all = [
        (0, (32, 0)),
        (1, (8, 0)),
        (3, (8, 0)),
        (4, (8, 0)),
        (5, (8, 0)),
    ];
    let models: Vec<&'static Model> = MODELS.iter().collect();
    let simulate = |nwp| simulate(nwp, &models);
    assert_eq!(simulate(42_000_000_000), all.into());
    // Without the learned model, 0.77 GB a day, and then without the gusts of ICON.
    for (nwp, whole) in [(38_500_000_000, 4), (37_000_000_000, 3)] {
        let counts = simulate(nwp);
        let is_whole = |rank: u8| counts[&rank].1 == 0;
        for rank in [0, 1, 3, 4, 5] {
            assert_eq!(is_whole(rank), rank <= whole, "{nwp}: {counts:?}");
        }
    }
    // Half of the ensembles, their precipitation stays.
    let counts = simulate(30_500_000_000);
    assert_eq!((counts[&0].1, counts[&1].1), (0, 0), "{counts:?}");
    assert!(counts[&3].1 > 0, "{counts:?}");
    assert_eq!((counts[&4].0, counts[&5].0), (0, 0), "{counts:?}");
}

/// The learned model outlives everything that the map can do without.
#[test]
fn aifs_with_a_voice_is_given_up_late() {
    let mut sources = all_models();
    sources.aifs_temperature = true;
    let models = models::switched_on(&sources);
    assert_eq!(models.len(), MODELS.len());
    // After the precipitation of the ensembles and before all other fields of theirs.
    let rank = models::AIFS_WITH_VOICE.portions[0].rank;
    for ensemble in ["gefs025", "ifs_ens025"] {
        let [water, rest] = model(ensemble).portions else {
            panic!("{ensemble}");
        };
        assert!(water.rank < rank && rank < rest.rank, "{ensemble}");
    }
    let simulate = |nwp| simulate(nwp, &models);
    assert!(simulate(42_000_000_000).values().all(|one| one.1 == 0));
    // With the key off it is not loaded at all with either of these.
    for nwp in [37_000_000_000, 30_000_000_000] {
        let counts = simulate(nwp);
        assert_eq!(counts[&2], (8, 0), "{counts:?}");
        assert_eq!((counts[&0].1, counts[&1].1), (0, 0), "{counts:?}");
        assert!(counts[&3].1 > 0 && counts[&4].0 == 0, "{counts:?}");
    }
    let counts = simulate(37_000_000_000);
    assert!(!counts.contains_key(&5));
}

/// The settings with all models switched on.
fn all_models() -> ala::config::ValleySources {
    let mut sources = settings().node.sources;
    for one in [
        &mut sources.gfs025,
        &mut sources.icon13,
        &mut sources.ifs025,
        &mut sources.ifs_o1280,
        &mut sources.gefs025,
        &mut sources.ifs_ens025,
        &mut sources.aifs025,
    ] {
        *one = true;
    }
    sources
}

/// Without the wind of the members everything else has its place in a much smaller budget.
#[test]
fn ensembles_without_wind_need_less() {
    let mut sources = all_models();
    let needed = |sources: &ala::config::ValleySources| {
        let models = models::switched_on(sources);
        assert_eq!(models.len(), MODELS.len());
        let mut nwp = 42_000_000_000;
        while simulate(nwp, &models)
            .values()
            .all(|(_, refused)| *refused == 0)
        {
            nwp -= 1_000_000_000;
        }
        nwp + 1_000_000_000
    };
    let usual = needed(&sources);
    sources.ensemble_wind = false;
    let windless = needed(&sources);
    assert!(usual - windless >= 6_000_000_000, "{usual} {windless}");
}

#[test]
fn whole_files_follow_the_service_with_the_windows() {
    // What the service answers about the lead 1, and whether the whole file is asked for
    // at the first poll.
    for (answer, is_replaced) in [
        (None, false),
        (Some("404 Not Found"), false),
        (Some("403 Forbidden"), true),
        (Some("429 Too Many Requests"), true),
        (Some("500 Internal Server Error"), true),
        (Some("200 OK"), true),
    ] {
        let name = answer.map_or("good", |one| &one[..3]);
        let service = gfs(&format!("window-{name}"));
        let mut files = gfs(&format!("window-{name}-files"));
        // A refusal is remembered by the name of the host.
        files.host.set_host(Some("localhost")).unwrap();
        for lead_h in 0..3 {
            service.site().publish_window(0, lead_h, &messages(lead_h));
            files.site().publish(0, lead_h, &messages(lead_h));
        }
        match answer {
            Some("200 OK") => service.site().page = Some((".f001&", b"<html>busy".to_vec())),
            Some(status) => service.site().broken = Some((".f001&", status)),
            None => {}
        }
        let valley = Valley::new(&service.dir, LARGE, &["gfs025"]);
        valley.set_complete("gfs025", RUN - 6 * HOUR);
        let mut lane = valley.lane(vec![valley.windows(&service, &files, 2)]);
        valley.at(215);
        let (_, outcome) = step(&mut lane).unwrap();
        let is_absent = answer == Some("404 Not Found");
        assert_eq!(outcome.is_complete, !is_absent, "{name}: {outcome:?}");
        assert_eq!(outcome.is_early, is_absent, "{name}: {outcome:?}");
        let paths = asked(&files);
        assert_eq!(!paths.is_empty(), is_replaced, "{name}: {paths:?}");
        assert!(!paths.iter().any(|path| path.contains(".f000")), "{name}");
        if is_absent {
            // The service is late by more than an hour, but the files are there.
            valley.at(215 + 59);
            assert!(step(&mut lane).unwrap().1.is_early);
            assert!(asked(&files).is_empty());
            valley.at(215 + 59 + 17);
            assert!(step(&mut lane).unwrap().1.is_complete);
            assert!(!asked(&files).is_empty());
        }
        assert_eq!(valley.complete("gfs025"), Some(RUN), "{name}");
        // Every field is there once, whoever has given it.
        let fields = service.fields("2026-12-29T00:00:00Z");
        assert!(fields.iter().all(|one| one.revision == 1), "{name}");
        let keys: BTreeSet<String> = fields
            .iter()
            .map(|one| format!("{:?}", one.record.key))
            .collect();
        assert_eq!(keys.len(), fields.len(), "{name}");

        // Only a refusal of access is remembered.
        if name == "429" {
            // Its provider is still on a pause by the clock of the machine.
            continue;
        }
        asked(&service);
        service.site().broken = None;
        valley.at(360 + 215);
        step(&mut lane).unwrap();
        assert_eq!(
            asked(&service).is_empty(),
            answer == Some("403 Forbidden"),
            "{name}"
        );
    }
}

#[test]
fn refused_request_is_not_taken_for_an_absent_run() {
    let has_runs = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let is_working = Arc::clone(&has_runs);
    let site = Emulator::new(
        |head, _| head.to_owned(),
        move |head: &String| {
            let is_known = head.contains("run=2026-12-28T18");
            if is_known && is_working.load(Ordering::SeqCst) {
                (200, "{}".to_owned())
            } else {
                (400, r#"{"error":true}"#.to_owned())
            }
        },
    );
    let stand = gfs("single");
    let valley = Valley::new(&stand.dir, LARGE, &["ifs_o1280"]);
    let base = Url::parse(&format!("{}/v1/forecast", site.url)).unwrap();
    let loader = open_meteo::Loader::new(
        valley.route(&base, 100_000),
        "ifs_o1280".parse().unwrap(),
        settings().project.station.location(),
        SnapshotStore::open(&stand.dir, Mode::Shadow).unwrap(),
        Catalog::open(&stand.dir, Mode::Shadow).unwrap(),
        Arc::clone(&valley.now),
    );
    let watch = Watch::new(model("ifs_o1280"), Source::OpenMeteo(vec![loader]));
    let mut lane = valley.lane(vec![watch]);
    valley.set_complete("ifs_o1280", RUN - 6 * HOUR);
    valley.at(335);
    let (_, outcome) = step(&mut lane).unwrap();
    assert!(outcome.is_early && outcome.problem.is_none(), "{outcome:?}");
    // One question about each of the two runs.
    assert_eq!(site.asked().len(), 2);

    has_runs.store(false, Ordering::SeqCst);
    valley.at(335 + 17);
    let (_, outcome) = step(&mut lane).unwrap();
    assert!(!outcome.is_early);
    assert!(outcome.problem.unwrap().contains("for any run"));
}

/// Nothing but the thread itself is absent here: it would go to the real hosts.
#[test]
fn every_source_has_its_loader() {
    let mut config = settings();
    assert!(models::switched_on(&config.node.sources).is_empty());
    start(&config).unwrap();
    assert!(!config.node.root.exists());
    config.node.sources.gfs025 = true;
    config.node.mode = Mode::Synthetic;
    let error = start(&config).unwrap_err().to_string();
    assert!(error.contains("sources are real"), "{error}");
    assert!(!config.node.root.exists());

    let stand = gfs("lanes");
    config.node.root = stand.dir.clone();
    let all: Vec<&'static Model> = MODELS.iter().collect();
    let valley = Valley::new(&stand.dir, LARGE, &[]);
    let lanes = lanes(&config, &all, &valley.shared.downloader, &valley.now).unwrap();
    // One for every provider, the deterministic run before its ensemble.
    let names = lanes.iter().map(|lane| {
        let watches = lane.watches.iter();
        watches.map(|one| one.model.source).collect::<Vec<_>>()
    });
    let expected: [&[&str]; 4] = [
        &["gfs025", "gefs025"],
        &["icon13"],
        &["ifs025", "ifs_ens025", "aifs025"],
        &["ifs_o1280"],
    ];
    assert!(names.eq(expected));
    for lane in &lanes {
        for watch in &lane.watches {
            match &watch.source {
                Source::Grib(hosts) => {
                    let product = product(watch.model.source).unwrap();
                    assert_eq!(hosts.len(), product.bases.len());
                    assert!(!hosts[0].is_window());
                }
                Source::Icon(hosts) => {
                    assert_eq!((watch.model.source, hosts.len()), ("icon13", 1));
                }
                Source::OpenMeteo(ways) => {
                    assert_eq!((watch.model.source, ways.len()), ("ifs_o1280", 1));
                }
            }
        }
    }
    assert_eq!(LAST_LEAD_H, 96);
    drop(lanes);

    // The service with the windows goes before the whole files, and only GFS has it.
    config.node.sources.gfs_window = true;
    config.node.sources.open_meteo_storage = true;
    config.node.sources.mirrors.dwd = Some(
        ["https://a.example.org/", "https://b.example.org/"]
            .map(str::to_owned)
            .into(),
    );
    let lanes = models::lanes(&config, &all, &valley.shared.downloader, &valley.now).unwrap();
    for watch in lanes.iter().flat_map(|lane| &lane.watches) {
        match &watch.source {
            Source::Grib(hosts) => {
                let product = product(watch.model.source).unwrap();
                let windows = usize::from(watch.model.source == "gfs025");
                assert_eq!(hosts.len(), product.bases.len() + windows);
                let is_window = hosts.iter().map(|one| one.is_window());
                assert!(is_window.eq((0..hosts.len()).map(|number| number < windows)));
            }
            Source::Icon(hosts) => assert_eq!(hosts.len(), 2),
            Source::OpenMeteo(ways) => assert_eq!(ways.len(), 2),
        }
    }
}

#[test]
fn stations_are_polled_again_and_again() {
    let stand = gfs("stations");
    let valley = Valley::new(&stand.dir, LARGE, &[]);
    // A host that has refused access is not asked any more.
    for (status, is_asked_again) in [(500, true), (403, false)] {
        let site = Emulator::new(
            |head, _| head.to_owned(),
            move |_: &String| (status, String::new()),
        );
        let poller = Poller::new(
            wis2::Node::new(&site.url, wis2::stations(None)).unwrap(),
            Arc::clone(&valley.shared.downloader),
            SnapshotStore::open(&stand.dir, Mode::Shadow).unwrap(),
            Stations::open(&stand.dir, Mode::Shadow).unwrap(),
            Arc::clone(&valley.now),
        );
        let polling = poll_stations(poller.unwrap(), Duration::from_millis(10));
        // The owner allows one question a second.
        let polling = async { time::timeout(Duration::from_secs(4), polling).await };
        assert!(block_on(polling).is_err());
        assert_eq!(site.asked().len() > 1, is_asked_again, "{status}");
    }
}
