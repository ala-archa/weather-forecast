//! T18: the state of both nodes goes to a later program and back to the previous one.
//!
//! Started by `tools/rollback-check.sh`, which builds the programs: `old` from an earlier
//! commit, `new` from this tree and `next` with one more step of every schema. The state
//! is written by the programs themselves. What needs an external source comes in through
//! the same stores.

use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock};

use rusqlite::Connection;
use rusqlite::types::ValueRef;

use ala::config::load_valley;
use ala::core::stations::{FACTS, Trained};
use ala::domain::{Quality, StationSample, StationSeries};
use ala::geo::Frame;
use ala::ingest::ControlPoint;
use ala::store::{
    Channel, Granule, Limits, Models, Purpose, Scene, Scenes, StationAnswer, Stations, Traffic,
};

use super::*;

mod area;

/// Databases of the stand and of the programs that work without it.
const DATABASES: [&str; 13] = [
    "edge/journal/journal.db",
    "edge/state.db",
    "shadow/traffic/traffic.db",
    "valley/catalog/catalog.db",
    "valley/events/events.db",
    "valley/forecasts/forecasts.db",
    "valley/granules/granules.db",
    "valley/observations/observations.db",
    "valley/outbox/state.db",
    "valley/outings/forecasts/forecasts.db",
    "valley/outings/outings.db",
    "valley/scenes/scenes.db",
    "valley/stations/stations.db",
];
/// The server opens it only when an evening comes.
const OF_EVENINGS: &str = "valley/outings/forecasts/forecasts.db";
const OF_THE_NEXT: &str = "of_the_next_version";
/// Everything else is only added to. These tell where the node is now and are looked at
/// apart from the others.
const CHANGING: [&str; 16] = [
    "asked",
    "blocks",
    "charges",
    "covered",
    "epochs",
    "findings",
    "journal",
    "pending",
    "periods",
    "refusals",
    "releases",
    "rereads",
    "skipped",
    "sqlite_sequence",
    "state",
    "streams",
];
/// Lines of the configuration that came one after another. An old program may not know some.
const NEW_KEYS: [&str; 11] = [
    "  aifs_temperature: false\n",
    "  ensemble_wind: true\n",
    "  gfs_window: false\n",
    "  open_meteo_storage: false\n",
    "clock_synced_file: null\n",
    "  frames_public: false\n",
    "  name: Ала-Арча\n",
    "  name: Хижина Рацека\n",
    "  basemap_dir: null\n",
    "  departures: true\n",
    "  departure_marks:\n    min_gust_ms: 15\n    max_cold_c: -20\n    min_water_mm: 1\n",
];
/// Limits of the outings, a program accepts only its own.
const WINDOW_KEYS: [&str; 2] = ["experiment_id: ", "  max_cold_c: "];
const STANDS: usize = 5;
const HOSTS: [&str; 5] = [
    "a.example",
    "b.example",
    "c.example",
    "d.example",
    "e.example",
];
const NOON: &str = "2026-01-01T12:00:00Z";
const NEXT_NOON: &str = "2026-01-02T12:00:00Z";
const VARIANT: &str = "trio/nearest/k65";

/// Rows of every table with their number, versions of the databases.
struct State {
    versions: BTreeMap<String, i64>,
    tables: BTreeMap<(String, String), BTreeSet<String>>,
}

/// What must never go back.
#[derive(Debug, PartialEq)]
struct Place {
    high_water: i64,
    active: i64,
    epoch: String,
    last: i64,
    confirmed: i64,
    issued: i64,
    through: i64,
}

impl State {
    fn number(&self, database: &str, table: &str, column: usize) -> i64 {
        self.word(database, table, column).parse().unwrap()
    }

    /// Value of a table with one row.
    fn word(&self, database: &str, table: &str, column: usize) -> &str {
        let rows = &self.tables[&(database.to_owned(), table.to_owned())];
        assert_eq!(rows.len(), 1, "{database} {table}");
        rows.first().unwrap().split('|').nth(column).unwrap()
    }

    fn count(&self, database: &str, table: &str) -> usize {
        self.tables[&(database.to_owned(), table.to_owned())].len()
    }

    fn place(&self) -> Place {
        let (hut, journal) = ("edge/state.db", "edge/journal/journal.db");
        Place {
            active: self.number(hut, "state", 1),
            high_water: self.number(hut, "state", 2),
            epoch: self.word(journal, "journal", 1).to_owned(),
            last: self.number(journal, "journal", 2),
            confirmed: self.number(journal, "journal", 3),
            issued: self.number("valley/outbox/state.db", "state", 2),
            through: self.number("valley/observations/observations.db", "epochs", 3),
        }
    }

    /// No row is lost or changed.
    fn keeps_rows(&self, before: &Self, what: &str) {
        for (name, rows) in &before.tables {
            if CHANGING.contains(&name.1.as_str()) || name.1 == OF_THE_NEXT {
                continue;
            }
            let now = self.tables.get(name);
            let now = now.unwrap_or_else(|| panic!("{what}: {name:?} is gone"));
            let lost = rows.difference(now).next();
            assert!(lost.is_none(), "{what}: {name:?} has lost {lost:?}");
        }
        for journal in [
            "edge/journal/journal.db",
            "valley/observations/observations.db",
        ] {
            assert_eq!(self.count(journal, "losses"), 0, "{what}: {journal}");
        }
    }

    /// The same, and no number goes back.
    fn follows(&self, before: &Self, what: &str) {
        self.keeps_rows(before, what);
        // Nothing of an unfinished release is sent again.
        let of_hut = |state: &Self, table: &str| {
            state.tables[&("edge/state.db".to_owned(), table.to_owned())].clone()
        };
        if of_hut(before, "pending") == of_hut(self, "pending") {
            assert!(
                of_hut(before, "blocks").is_subset(&of_hut(self, "blocks")),
                "{what}"
            );
        }
        for (name, version) in &before.versions {
            assert!(self.versions[name] >= *version, "{what}: version of {name}");
        }
        let (was, is) = (before.place(), self.place());
        assert!(
            is.high_water >= was.high_water
                && is.active >= was.active
                && is.last >= was.last
                && is.confirmed >= was.confirmed
                && is.issued >= was.issued
                && is.through >= was.through,
            "{what}: {was:?}, then {is:?}"
        );
        assert_eq!(is.epoch, was.epoch, "{what}");
    }
}

/// Every write to one database is noted, and one of them kills the node.
struct Kill<'a> {
    database: &'a str,
    /// None only notes them.
    at: Option<usize>,
}

/// A few stands at a time, so that none of them runs out of it.
fn in_turns<T: Send>(items: impl IntoIterator<Item = T>, work: impl Fn(T) + Sync) {
    let items = Mutex::new(items.into_iter().collect::<Vec<_>>());
    thread::scope(|scope| {
        for _ in 0..STANDS {
            scope.spawn(|| {
                loop {
                    let next = items.lock().unwrap().pop();
                    let Some(item) = next else { return };
                    work(item);
                }
            });
        }
    });
}

/// Whether the last write of a thread is that one, goes to that database and has not returned,
/// and the thread was killed after it.
fn is_killed_at(writes: &str, database: &str, number: usize) -> bool {
    let mut threads = BTreeMap::<&str, Vec<&str>>::new();
    for line in writes.lines() {
        let (thread, what) = line.split_once(' ').unwrap_or((line, ""));
        threads.entry(thread).or_default().push(what.trim());
    }
    threads.values().any(|lines| {
        let is_write = |line: &&str| line.starts_with("pwrite64(");
        let count = lines.iter().copied().filter(|line| is_write(line)).count();
        let Some(last) = lines.iter().rposition(is_write) else {
            return false;
        };
        // Another thread may split the line of a call in two.
        let (end, is_open) = match &lines[last + 1..] {
            [end] => (end, lines[last].ends_with("= ?")),
            [rest, end] => {
                let is_cut = lines[last].ends_with("<unfinished ...>");
                let is_rest = rest.starts_with("<... pwrite64 resumed>");
                (end, is_cut && is_rest && rest.ends_with("= ?"))
            }
            _ => return false,
        };
        count == number
            && lines[last].contains(&format!("{database}-wal>"))
            && is_open
            && *end == "+++ killed by SIGKILL +++"
    })
}

fn node_of(database: &str) -> &str {
    database.split_once('/').unwrap().0
}

fn programs(name: &str) -> PathBuf {
    let dir = std::env::var_os("ROLLBACK_PROGRAMS").expect("run tools/rollback-check.sh");
    let dir = PathBuf::from(dir).join(name);
    assert!(
        dir.join("weather-forecast-valley").is_file(),
        "{}",
        dir.display()
    );
    dir
}

fn program_from(build: &str, node: &str) -> PathBuf {
    programs(build).join(format!("weather-forecast-{node}"))
}

/// A file of the settings that the old program came with.
fn old_settings(name: &str) -> String {
    let file = programs("old").join(format!("config/weather-forecast-{name}.yaml"));
    fs::read_to_string(file).unwrap()
}

/// Whether the old program goes on with a database of the next version.
fn old_goes_on() -> bool {
    let told = fs::read_to_string(programs("old").join("later-version")).unwrap();
    match told.trim() {
        "goes-on" => true,
        "refuses" => false,
        other => panic!("{other}"),
    }
}

/// The only line that begins with this key.
fn line_of<'a>(settings: &'a str, key: &str) -> &'a str {
    let mut found = settings.lines().filter(|line| line.starts_with(key));
    let line = found.next().unwrap_or_else(|| panic!("no {key}"));
    assert!(found.next().is_none(), "{key}");
    line
}

/// By another process: a program that a thread of this one still writes cannot be started.
fn copy_program(from: &Path, to: &Path) {
    let (from, to) = (from.display(), to.display());
    let output = sh(&format!("cp '{from}' '{to}' && chmod 755 '{to}'"));
    assert!(output.status.success(), "{}", text(&output));
}

fn found_in_path(name: &str) -> PathBuf {
    let output = sh(&format!("readlink -f \"$(command -v {name})\""));
    PathBuf::from(text(&output).trim())
}

impl Stand {
    fn copy(&self, name: &str) -> Self {
        let dir = self.dir.with_file_name(format!("rollback-{name}"));
        if dir.exists() {
            fs::remove_dir_all(&dir).unwrap();
        }
        let (from, to) = (self.dir.display(), dir.display());
        assert!(sh(&format!("cp -a '{from}' '{to}'")).status.success());
        // Only this file names the state by its whole path.
        let alone = dir.join("config/weather-forecast-alone.yaml");
        let settings = fs::read_to_string(&alone).unwrap();
        let moved = settings.replace(&format!("root: {from}/"), &format!("root: {to}/"));
        assert_ne!(moved, settings);
        fs::write(alone, moved).unwrap();
        Self { dir }
    }

    /// Every version has its own configuration and gives it to the next one, see
    /// deploy/install.sh. The old program refuses the keys that it does not know.
    fn forget_new_keys(&self) {
        for (name, example) in [
            ("project", "project"),
            ("valley", "valley"),
            ("edge", "edge"),
            ("alone", "valley"),
        ] {
            let file = (self.dir).join(format!("config/weather-forecast-{name}.yaml"));
            if !file.exists() {
                continue;
            }
            let known = old_settings(example);
            let mut settings = fs::read_to_string(&file).unwrap();
            for key in NEW_KEYS.iter().filter(|key| !known.contains(**key)) {
                settings = settings.replace(key, "");
            }
            fs::write(file, settings).unwrap();
        }
    }

    /// The limits that the program of the valley came with, it may refuse any others.
    fn take_window_limits(&self, valley: &str) {
        let file = self.dir.join("config/weather-forecast-window-eval.yaml");
        let mut settings = fs::read_to_string(&file).unwrap();
        let own = if valley == "old" {
            old_settings("window-eval")
        } else {
            let name = "config/weather-forecast-window-eval.yaml";
            fs::read_to_string(format!("{REPOSITORY}/{name}")).unwrap()
        };
        for key in WINDOW_KEYS {
            let from = line_of(&settings, key).to_owned();
            settings = settings.replace(&from, line_of(&own, key));
        }
        fs::write(file, settings).unwrap();
    }

    /// Both nodes of the stopped stand come from this build from now on.
    fn install(&self, build: &str) {
        self.install_apart(build, build);
    }

    /// Every node comes from a build of its own.
    fn install_apart(&self, valley: &str, edge: &str) {
        if [valley, edge].contains(&"old") {
            self.forget_new_keys();
        }
        self.take_window_limits(valley);
        let bin = self.dir.join("bin");
        fs::create_dir_all(&bin).unwrap();
        // It looks for the nodes beside itself, a link would lead it away.
        copy_program(Path::new(LAB), &bin.join("weather-forecast-lab"));
        for (node, build) in [("valley", valley), ("edge", edge)] {
            let _ = fs::remove_file(bin.join(format!("weather-forecast-{node}")));
            std::os::unix::fs::symlink(
                program_from(build, node),
                bin.join(format!("weather-forecast-{node}")),
            )
            .unwrap();
        }
    }

    /// Starts the nodes of these builds and makes sure that it is them.
    fn up_apart(&self, valley: &str, edge: &str) {
        self.install_apart(valley, edge);
        self.up();
        for (node, command, build) in [
            ("valley", "run", valley),
            ("edge", "run", edge),
            ("edge", "map", edge),
        ] {
            let process = self.process(node, command);
            let program = fs::read_link(format!("/proc/{process}/exe")).unwrap();
            let wanted = fs::canonicalize(program_from(build, node)).unwrap();
            assert_eq!(program, wanted, "{node} {command}");
        }
    }

    /// The same, but one node is killed at one of its writes to the databases.
    fn install_with(&self, build: &str, kills: &[Kill]) {
        self.install(build);
        let node = node_of(kills[0].database);
        self.trace(&program_from(build, node), kills, node);
    }

    /// Puts a script that runs the program under strace instead of a node.
    fn trace(&self, program: &Path, kills: &[Kill], name: &str) {
        let bin = self
            .dir
            .join("bin")
            .join(format!("weather-forecast-{name}"));
        let paths: String = kills
            .iter()
            .map(|one| format!(" -P '{}-wal'", self.state(one.database).display()))
            .collect();
        let inject = kills[0].at.map_or(String::new(), |number| {
            format!(" -e inject=pwrite64:signal=KILL:when={number}")
        });
        // The hut runs two processes, each of them has a directory of its own.
        let traces = self.dir.join("traces");
        for old in [&traces, &bin] {
            let _ = fs::remove_dir_all(old);
            let _ = fs::remove_file(old);
        }
        fs::create_dir(&traces).unwrap();
        // The stand ends as soon as nobody holds the output of the node any more. That is
        // left to the shell, otherwise the last lines of strace would be lost.
        let script = format!(
            "#!/bin/sh\nmkdir '{0}'/$$\n'{1}' -f -y -q -o '{0}'/$$/writes{paths} \
             -e trace=pwrite64{inject} '{2}' \"$@\"\n\
             code=$?\necho $code > '{0}'/$$/ended\nexit $code\n",
            traces.display(),
            found_in_path("strace").display(),
            program.display(),
        );
        let draft = self.dir.join("script");
        fs::write(&draft, script).unwrap();
        copy_program(&draft, &bin);
    }

    /// What strace has told of every process: its writes and its exit code.
    fn traces(&self) -> Vec<(String, String)> {
        let read = |file: PathBuf| {
            let bytes = fs::read(file).unwrap_or_default();
            String::from_utf8_lossy(&bytes).into_owned()
        };
        let all = fs::read_dir(self.dir.join("traces")).unwrap();
        all.map(|one| one.unwrap().path())
            .map(|dir| (read(dir.join("writes")), read(dir.join("ended"))))
            .collect()
    }

    /// Whether a traced process was killed by the write that it was meant to be killed by.
    fn is_killed_by(&self, kill: &Kill) -> bool {
        let traces = self.traces();
        traces.iter().any(|(writes, ended)| {
            ended.trim() == "137" && is_killed_at(writes, kill.database, kill.at.unwrap())
        })
    }

    /// Starts the stand whose node is killed and waits for its end, or until the condition
    /// holds without a kill. Tells whether the node was killed. Any other end is an error.
    fn up_to_the_kill(&self, kill: &Kill, is_done: impl Fn(&Self) -> bool) -> bool {
        let started = self.lab("up", &[]);
        let deadline = Instant::now() + Duration::from_secs(240);
        let mut is_over = false;
        while started.status.success() && self.is_running() && !is_over {
            assert!(Instant::now() < deadline, "{}", self.log("valley"));
            thread::sleep(Duration::from_millis(100));
            is_over = is_done(self);
        }
        self.down();
        let is_killed = self.is_killed_by(kill);
        assert!(
            is_killed || is_over,
            "{}, write {:?}: the stand has ended by itself: {}\n{}",
            kill.database,
            kill.at,
            text(&started),
            self.log("stand"),
        );
        is_killed
    }

    /// Reads a copy: whoever closes a database last writes to it.
    fn read(&self) -> State {
        self.read_of(&DATABASES)
    }

    fn read_of(&self, names: &[&str]) -> State {
        let copy = self.dir.join("read");
        let (mut versions, mut tables) = (BTreeMap::new(), BTreeMap::new());
        for &name in names {
            fs::create_dir_all(&copy).unwrap();
            let file = copy.join("one.db");
            fs::copy(self.state(name), &file).unwrap();
            let log = self.state(&format!("{name}-wal"));
            if log.exists() {
                fs::copy(log, copy.join("one.db-wal")).unwrap();
            }
            let database = Connection::open(&file).unwrap();
            let one = |text: &str| -> String {
                let value = database.query_row(text, [], |row| Ok(shown(row.get_ref(0)?)));
                value.unwrap_or_else(|error| panic!("{name}: {error}"))
            };
            assert_eq!(one("PRAGMA integrity_check"), "ok", "{name}");
            versions.insert(name.to_owned(), one("PRAGMA user_version").parse().unwrap());
            for (table, rows) in rows_of(&database) {
                tables.insert((name.to_owned(), table), rows);
            }
            drop(database);
            fs::remove_dir_all(&copy).unwrap();
        }
        State { versions, tables }
    }

    /// Runs a command of the valley server that does not belong to the stand.
    fn command(&self, build: &str, args: &[&str]) -> Output {
        let config = self.dir.join("config");
        Command::new(program_from(build, "valley"))
            .arg(args[0])
            .args([
                config.join("weather-forecast-project.yaml"),
                config.join("weather-forecast-alone.yaml"),
            ])
            .args(&args[1..])
            .output()
            .unwrap()
    }

    /// The hut shows the release in force and those before it.
    fn shows(&self, seq: u64) {
        wait_for_active(self, seq);
        let kept = fs::read_dir(self.state("edge/releases")).unwrap();
        let kept: BTreeSet<u64> = kept
            .filter_map(|one| one.unwrap().file_name().to_str()?.parse().ok())
            .collect();
        assert!(kept.len() > 1 && kept.last() == Some(&seq), "{kept:?}");
        for seq in kept {
            // Hours of the former ones that have passed are not given any more.
            let point = format!("/map/v1/releases/{seq}/point?col=59&row=51&first=36&count=24");
            let series = self.fetch(&point)["series"].clone();
            assert_eq!(series.as_array().unwrap().len(), 24);
        }
    }

    /// Of a database that may be in use. Nothing when its copy was made at a bad moment.
    fn version(&self, database: &str) -> Option<i64> {
        self.ask(database, "PRAGMA user_version")
    }

    /// One number of a database that may be in use.
    fn ask(&self, database: &str, question: &str) -> Option<i64> {
        let copy = self.dir.join("version.db");
        let log = self.dir.join("version.db-wal");
        for old in [&log, &self.dir.join("version.db-shm")] {
            let _ = fs::remove_file(old);
        }
        // Whoever closes a database last takes its log away.
        let _ = fs::copy(self.state(&format!("{database}-wal")), &log);
        fs::copy(self.state(database), &copy).ok()?;
        let opened = Connection::open(&copy).ok()?;
        opened.query_row(question, [], |row| row.get(0)).ok()
    }

    fn wait_for_versions(&self, before: &BTreeMap<String, i64>) {
        for (name, version) in before {
            if node_of(name) != "shadow" && name != OF_EVENINGS {
                wait_until(name, || self.version(name) == Some(version + 1));
            }
        }
    }
}

fn rows_of(database: &Connection) -> Vec<(String, BTreeSet<String>)> {
    let mut names = database
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap();
    let names = names.query_map([], |row| row.get::<_, String>(0)).unwrap();
    let read = |table: String| {
        let mut rows = database.prepare(&format!("SELECT * FROM {table}")).unwrap();
        let columns = rows.column_count();
        let rows = rows.query_map([], |row| {
            let values = (0..columns).map(|one| Ok(shown(row.get_ref(one)?)));
            Ok(values.collect::<rusqlite::Result<Vec<_>>>()?.join("|"))
        });
        let rows = rows.unwrap().map(Result::unwrap).collect();
        (table, rows)
    };
    names.map(Result::unwrap).map(read).collect()
}

fn shown(value: ValueRef) -> String {
    match value {
        ValueRef::Null => "null".to_owned(),
        ValueRef::Integer(number) => number.to_string(),
        ValueRef::Real(number) => format!("{number:?}"),
        ValueRef::Text(bytes) => String::from_utf8(bytes.to_vec()).unwrap(),
        ValueRef::Blob(bytes) => Sha256Digest::of(bytes).to_string(),
    }
}

/// Stopped stand that the old program has filled: two releases at the hut, a part of the
/// third one, measurements that the valley does not have, both experiments in shadow.
fn filled() -> &'static Stand {
    static FILLED: OnceLock<ManuallyDrop<Stand>> = OnceLock::new();
    FILLED.get_or_init(|| {
        let stand = Stand::with_models("rollback");
        stand.configure(
            "project",
            &[("ensembles: [ifs_ens025, gefs025]", "ensembles: [gefs025]")],
        );
        stand.configure("edge", &[("poll_s: 120", "poll_s: 1")]);
        experiments(&stand, true);
        stand.install("old");
        stand.up();
        stand.wait_for(FIRST_RUN);
        stand.advance(11);
        wait_for_active(&stand, 1);
        stand.wait_for("ifs025 of 2026-01-01T06:00:00Z: ");
        stand.down();
        add_ensemble(&stand, "2026-01-01T00:00:00Z", "2026-01-01T11:30:00Z");
        add_station(&stand);
        add_picture(&stand, "2026-01-01", None);
        fill_alone(&stand);
        stand.up();
        stand.advance(1);
        wait_for_active(&stand, 2);
        stand.wait_for(&format!("outings after {NOON}: 207 forecasts"));
        stand.wait_for(&format!("candidates of the temperature for {NOON}"));
        stand.link("down");
        stand.advance(1);
        stand.wait_for("release 3 from 2026-01-01T13:00:00Z");
        stand.wait_for("candidates of the temperature for 2026-01-01T13:00:00Z");
        let left = receive_a_part(&stand, 3, 84);
        assert!(left > 0 && left < 85, "{left}");
        // A quarter of an hour without the link, the hut goes on measuring.
        let before = stand.log("station").matches("query=").count();
        assert!(stand.lab("advance", &["900"]).status.success());
        wait_until("the quarter is measured", || {
            stand.log("station").matches("query=").count() > before + 21
        });
        stand.down();

        let state = stand.read();
        for ((database, table), rows) in &state.tables {
            println!("{database} {table}: {}", rows.len());
        }
        for (database, table) in [
            ("edge/journal/journal.db", "events"),
            ("edge/state.db", "blocks"),
            ("edge/state.db", "pending"),
            ("shadow/traffic/traffic.db", "charges"),
            ("shadow/traffic/traffic.db", "refusals"),
            ("valley/catalog/catalog.db", "fields"),
            ("valley/events/events.db", "events"),
            ("valley/forecasts/forecasts.db", "hours"),
            ("valley/granules/granules.db", "scenes"),
            ("valley/observations/observations.db", "events"),
            ("valley/outbox/state.db", "releases"),
            ("valley/outings/forecasts/forecasts.db", "forecasts"),
            ("valley/outings/outings.db", "entries"),
            ("valley/scenes/scenes.db", "scenes"),
            ("valley/stations/stations.db", "samples"),
        ] {
            assert!(state.count(database, table) > 0, "{database} {table}");
        }
        let place = state.place();
        assert_eq!((place.active, place.high_water, place.issued), (2, 3, 3));
        assert!(place.last > place.confirmed, "{place:?}");
        ManuallyDrop::new(stand)
    })
}

/// Switches both experiments of the valley server.
fn experiments(stand: &Stand, is_on: bool) {
    for name in ["temp-eval", "window-eval"] {
        let example =
            fs::read_to_string(format!("{REPOSITORY}/config/weather-forecast-{name}.yaml"))
                .unwrap();
        assert_eq!(example.matches("mode: \"off\"").count(), 1);
        let settings = if is_on {
            example.replace("mode: \"off\"", "mode: shadow")
        } else {
            example
        };
        fs::write(
            stand
                .dir
                .join(format!("config/weather-forecast-{name}.yaml")),
            settings,
        )
        .unwrap();
    }
}

fn add_station(stand: &Stand) {
    let ready = "2026-01-01T11:30:00Z";
    let mut stations = Stations::open(&stand.state("valley"), Mode::Synthetic).unwrap();
    let series = StationSeries {
        source: "isoc".parse().unwrap(),
        station: "Adygene".to_owned(),
        channel: "demo".to_owned(),
        host: "demo".to_owned(),
        device: String::new(),
        field: "temperature".to_owned(),
        unit: "degC".to_owned(),
    };
    let samples = (0..60).map(|minute| StationSample {
        observed_at: format!("2026-01-01T10:{minute:02}:00Z").parse().unwrap(),
        since: None,
        is_rounded: false,
        value: Some(-10.0 - f64::from(minute) / 60.0),
        text: None,
        message: None,
        qc: Quality::Ok,
    });
    let time = |text: &str| text.parse::<UtcSecond>().unwrap();
    let answer = StationAnswer {
        source: series.source.clone(),
        channel: series.channel.clone(),
        fields: BTreeSet::new(),
        window: (time("2026-01-01T10:00:00Z"), time("2026-01-01T11:00:00Z")),
        settled_until: time("2026-01-01T11:00:00Z"),
        series: [(series, samples.collect())].into(),
        sha256: Sha256Digest::of(b"demo"),
        received_at: ready.parse().unwrap(),
    };
    let now = || Some(ready.parse().unwrap());
    let taken = stations.accept(Origin::Demo, &answer, &BTreeSet::new(), now);
    assert_eq!(taken.unwrap().new, 60);
}

/// A picture of each satellite, taken in the night before the day is over at the valley.
fn add_picture(stand: &Stand, day: &str, strip: Option<&str>) {
    let root = stand.state("valley");
    let at = |time: &str| -> UtcInstant { format!("{day}T{time}:00Z").parse().unwrap() };
    let scene = Scene {
        tile: "MGRS-43TDH".to_owned(),
        datatake: format!("GS2B_{day}"),
        strip: strip.map(str::to_owned),
        id: format!("S2B_{day}_{strip:?}"),
        platform: "sentinel-2b".to_owned(),
        baseline: "05.13".to_owned(),
        acquired_at: at("06:00"),
        generated_at: at("08:00"),
        updated_at: at("09:00"),
        uri: "demo:picture".to_owned(),
        etag: None,
        frame: Frame::default(),
        parser: "demo-1".to_owned(),
        first_seen: at("11:40"),
        received_at: at("11:40"),
        decoded_at: at("11:40"),
        sha256: Sha256Digest::of(b"picture"),
        rejection: None,
    };
    let mut scenes = Scenes::<Scene>::open(&root, Mode::Synthetic).unwrap();
    let now = || Some(at("11:40"));
    scenes.admit(Origin::Demo, &scene, now).unwrap();
    let granule = Granule {
        platform: "noaa-20".to_owned(),
        product: "demo".to_owned(),
        id: format!("demo-{day}"),
        scan_start: at("06:00"),
        scan_end: at("06:06"),
        generated_at: at("08:00"),
        updated_at: at("09:00"),
        uri: "demo:granule".to_owned(),
        etag: "demo".to_owned(),
        size: 7,
        parser: "demo-1".to_owned(),
        first_seen: at("11:40"),
        received_at: at("11:40"),
        decoded_at: at("11:40"),
        sha256: Sha256Digest::of(b"granule"),
        rejection: None,
    };
    let mut granules = Scenes::<Granule>::open(&root, Mode::Synthetic).unwrap();
    granules.admit(Origin::Demo, &granule, now).unwrap();
}

/// The budget of the traffic and the learned models, a stand never opens them.
fn fill_alone(stand: &Stand) {
    let root = stand.state("shadow");
    fs::create_dir(&root).unwrap();
    let example =
        fs::read_to_string(format!("{REPOSITORY}/config/weather-forecast-valley.yaml")).unwrap();
    let alone = example.replace(
        "root: /srv/weather-forecast\n",
        &format!("root: {}\n", root.display()),
    );
    assert_ne!(alone, example);
    let config = stand.dir.join("config");
    fs::write(config.join("weather-forecast-alone.yaml"), alone).unwrap();
    stand.forget_new_keys();

    let now = UtcInstant::from_unix(1_780_000_000, 0).unwrap();
    let limits = Limits {
        all: 1000,
        nwp: 800,
        service: 100,
    };
    let mut traffic = Traffic::open(&root, limits, now).unwrap();
    let mut reserve = || {
        let lease = traffic.reserve(now, "gfs025", Channel::Nwp, Purpose::Data, 100);
        lease.unwrap()
    };
    let (first, _never_settled) = (reserve(), reserve());
    traffic.settle(&first, Some(now), 40).unwrap();
    for host in HOSTS {
        traffic.refuse(host, 403, now).unwrap();
    }

    let config = load_valley(
        &config.join("weather-forecast-project.yaml"),
        &config.join("weather-forecast-alone.yaml"),
    )
    .unwrap();
    let station = &config.project.station;
    let models = Models::at(&root);
    for number in 0..2 {
        let model = Trained {
            facts: FACTS.map(str::to_owned).to_vec(),
            facts_version: 1,
            variant: VARIANT.to_owned(),
            station: station.id.clone(),
            station_version: ControlPoint::hut(station.location(), station.elevation_m).version(),
            from: "2025-11-01T00:00:00Z".parse().unwrap(),
            until: "2025-12-01T00:00:00Z".parse().unwrap(),
            rows_sha256: Sha256Digest::of(&[number]),
            program: "demo".to_owned(),
            lines: BTreeMap::new(),
            controls: BTreeMap::new(),
        };
        let digest = models.keep(&model).unwrap().to_string();
        let output = stand.command("old", &["model", "choose", &digest]);
        assert!(output.status.success(), "{}", text(&output));
    }
}

/// The model in force and the one before it are there, the refused host is known.
fn works_alone(stand: &Stand, build: &str, host: &str) {
    let output = stand.command(build, &["model", "show"]);
    assert!(output.status.success(), "{build}: {}", text(&output));
    let output = stand.command(build, &["allow", host]);
    assert!(output.status.success(), "{build}: {}", text(&output));
}

/// The stand works until 11 UTC of the next day and gets the runs that its last evening
/// needs.
fn work_until_the_evening(stand: &Stand, hours: u32) {
    stand.up();
    stand.advance(hours);
    stand.wait_for("ifs025 of 2026-01-02T06:00:00Z: ");
    stand.down();
    add_ensemble(stand, "2026-01-02T00:00:00Z", "2026-01-02T11:30:00Z");
}

/// Stopped stand of the old program, the next evening is due.
fn before_the_evening(name: &str) -> Stand {
    let stand = filled().copy(name);
    work_until_the_evening(&stand, 22);
    stand.link("up");
    stand.advance(1);
    stand
}

/// Works through the hour that has come and tells the state after it.
fn hour_of(stand: &Stand, seq: u64, hour: &str) -> State {
    stand.wait_for(&format!("release {seq} from {hour}"));
    stand.shows(seq);
    stand.wait_for(&format!("candidates of the temperature for {hour}"));
    stand.down();
    let state = stand.read();
    let place = state.place();
    let seq = i64::try_from(seq).unwrap();
    assert_eq!(
        (place.active, place.high_water, place.issued),
        (seq, seq, seq)
    );
    state
}

#[test]
#[ignore = "needs the programs of tools/rollback-check.sh"]
fn state_goes_to_the_next_program_and_back() {
    let stand = before_the_evening("forth-and-back");
    let first = stand.read();

    // The next program adds its tables to the databases of the old one.
    stand.install("next");
    stand.up();
    works_alone(&stand, "next", HOSTS[0]);
    let second = hour_of(&stand, 4, NEXT_NOON);
    assert!(
        stand
            .log("valley")
            .contains(&format!("outings after {NEXT_NOON}: 207 forecasts"))
    );
    second.follows(&first, "next after old");
    for name in DATABASES {
        assert_eq!(second.versions[name], first.versions[name] + 1, "{name}");
        assert_eq!(second.count(name, OF_THE_NEXT), 40, "{name}");
    }

    // The previous one goes on with them and leaves the tables alone.
    stand.install("new");
    stand.up();
    stand.shows(4);
    works_alone(&stand, "new", HOSTS[1]);
    stand.advance(1);
    let third = hour_of(&stand, 5, "2026-01-02T13:00:00Z");
    third.follows(&second, "new after next");
    assert_eq!(third.versions, second.versions);
    for name in DATABASES {
        assert_eq!(third.count(name, OF_THE_NEXT), 40, "{name}");
    }

    if old_goes_on() {
        stand.install("old");
        stand.up();
        works_alone(&stand, "old", HOSTS[2]);
        stand.advance(1);
        let fourth = hour_of(&stand, 6, "2026-01-02T14:00:00Z");
        fourth.follows(&third, "old after next");
        assert_eq!(fourth.versions, third.versions);
        stand.install("next");
        stand.up();
        works_alone(&stand, "next", HOSTS[3]);
        stand.advance(1);
        let fifth = hour_of(&stand, 7, "2026-01-02T15:00:00Z");
        fifth.follows(&fourth, "next again");
        return;
    }
    // The old one knows only its own version. It must refuse and change nothing.
    stand.install("old");
    let output = stand.lab("up", &[]);
    assert!(!output.status.success());
    let output = stand.command("old", &["allow", HOSTS[2]]);
    assert!(!output.status.success(), "{}", text(&output));
    assert!(
        text(&output).contains("version 2 is not supported"),
        "{}",
        text(&output)
    );
    assert!(
        stand
            .log("valley")
            .contains("of version 4 is not supported")
    );
    let fourth = stand.read();
    assert!(fourth.tables == third.tables && fourth.versions == third.versions);

    stand.install("next");
    stand.up();
    works_alone(&stand, "next", HOSTS[2]);
    stand.advance(1);
    let fifth = hour_of(&stand, 6, "2026-01-02T14:00:00Z");
    fifth.follows(&third, "next again");
}

/// Both have the same databases, so the way back to the old program is open as well.
#[test]
#[ignore = "needs the programs of tools/rollback-check.sh"]
fn old_program_goes_on_after_the_new_one() {
    let stand = filled().copy("old");
    let first = stand.read();
    stand.install("new");
    // Only the new one knows of strips.
    add_picture(&stand, "2026-01-01", Some("S1"));
    stand.up();
    works_alone(&stand, "new", HOSTS[0]);
    stand.link("up");
    stand.advance(1);
    let second = hour_of(&stand, 4, "2026-01-01T14:00:00Z");
    second.follows(&first, "new after old");
    assert_eq!(second.versions, first.versions);
    stand.install("old");
    stand.up();
    stand.shows(4);
    works_alone(&stand, "old", HOSTS[1]);
    stand.advance(1);
    let third = hour_of(&stand, 5, "2026-01-01T15:00:00Z");
    third.follows(&second, "old after new");
}

/// Every write of a migration to every database is the last one of the process once.
#[test]
#[ignore = "needs the programs of tools/rollback-check.sh"]
fn killed_migration_leaves_the_old_database_or_the_next_one() {
    let usual = filled();
    let evening = before_the_evening("migration-evening");
    let first = usual.read();
    let first_of_evenings = evening.read();
    let count = Mutex::new([0; 3]);
    in_turns(DATABASES, |database| {
        let (base, first) = match database {
            OF_EVENINGS => (&evening, &first_of_evenings),
            _ => (usual, &first),
        };
        let name = database.replace('/', "-");
        let (mut number, mut is_new) = (0, false);
        while !is_new {
            number += 1;
            let what = format!("{database}, write {number}");
            let stand = base.copy(&format!("migration-{name}"));
            let is_killed;
            (is_new, is_killed) = kill_migration(&stand, first, database, number);
            let (index, how) = match (is_new, is_killed) {
                (false, _) => (0, "killed, the old database"),
                (true, true) => (1, "killed, the next database"),
                (true, false) => (2, "not reached, the next database"),
            };
            count.lock().unwrap()[index] += 1;
            println!("{what}: {how}");
            go_on(&stand, first, database, (number, is_new), &what);
        }
        assert!(number > 5, "{database}: only {number} writes");
    });
    let [inside, after, never] = count.into_inner().unwrap();
    println!("killed inside of a migration {inside}, after it {after}, not reached {never}");
}

/// After a killed migration the way back is open, and the next program makes it whole.
fn go_on(
    stand: &Stand,
    first: &State,
    database: &str,
    (number, is_new): (usize, bool),
    what: &str,
) {
    if node_of(database) == "shadow" {
        works_alone(stand, if is_new { "new" } else { "old" }, HOSTS[1]);
        works_alone(stand, "next", HOSTS[2]);
    } else if database == OF_EVENINGS && number % 2 == 0 {
        // Whoever finishes the evening leaves nothing to the next one.
        stand.install("new");
        stand.up();
        stand.wait_for(&format!("outings after {NEXT_NOON}: 207 forecasts"));
        stand.down();
        let last = stand.read();
        last.follows(first, what);
        assert_eq!(is_new, last.versions[database] > first.versions[database]);
        return;
    } else {
        if database != OF_EVENINGS {
            stand.install("new");
            stand.up();
            stand.down();
            stand.read().follows(first, what);
        }
        stand.install("next");
        stand.up();
        stand.wait_for_versions(&first.versions);
        wait_until(database, || {
            stand.version(database) == Some(first.versions[database] + 1)
        });
        stand.down();
    }
    let last = stand.read();
    last.follows(first, what);
    assert_eq!(last.versions[database], first.versions[database] + 1);
}

/// Tells whether the database has the next version already and whether the write that was
/// asked for has killed the program.
fn kill_migration(stand: &Stand, first: &State, database: &str, number: usize) -> (bool, bool) {
    let kill = Kill {
        database,
        at: Some(number),
    };
    let is_killed = if node_of(database) == "shadow" {
        // The same script, but without a stand around it.
        fs::create_dir_all(stand.dir.join("bin")).unwrap();
        let program = program_from("next", "valley");
        stand.trace(&program, std::slice::from_ref(&kill), "alone");
        let config = stand.dir.join("config");
        let output = Command::new(stand.dir.join("bin/weather-forecast-alone"))
            .arg("allow")
            .args([
                config.join("weather-forecast-project.yaml"),
                config.join("weather-forecast-alone.yaml"),
            ])
            .arg(HOSTS[0])
            .output()
            .unwrap();
        let is_killed = stand.is_killed_by(&kill);
        assert!(is_killed || output.status.success(), "{}", text(&output));
        is_killed
    } else {
        stand.install_with("next", std::slice::from_ref(&kill));
        let step = first.versions[database] + 1;
        // A write that does not come at the start belongs to the work after the migration.
        stand.up_to_the_kill(&kill, |stand| {
            stand.version(database) == Some(step) && {
                thread::sleep(Duration::from_secs(3));
                true
            }
        })
    };
    let state = stand.read();
    state.follows(first, database);
    let has_table = state
        .tables
        .contains_key(&(database.to_owned(), OF_THE_NEXT.to_owned()));
    let is_new = state.versions[database] == first.versions[database] + 1;
    // All of it or nothing.
    assert_eq!(has_table, is_new, "{database}, write {number}");
    if has_table {
        assert_eq!(state.count(database, OF_THE_NEXT), 40);
    } else {
        assert_eq!(state.versions[database], first.versions[database]);
        assert!(is_killed, "{database}, write {number}");
    }
    (is_new, is_killed)
}

/// The next program is killed while it works, and the previous one goes on.
#[test]
#[ignore = "needs the programs of tools/rollback-check.sh"]
fn previous_program_goes_on_after_a_killed_write() {
    let ready = before_the_evening("writes");
    ready.install("next");
    let first = ready.read();
    // The evening brings writes to all of them.
    let is_done = |stand: &Stand| {
        let log = stand.log("valley");
        log.contains(&format!("outings after {NEXT_NOON}: "))
            && log.contains(&format!("candidates of the temperature for {NEXT_NOON}"))
            // The node may be killed at any moment, so it is not asked.
            && stand.ask("edge/state.db", "SELECT active FROM state") == Some(4)
    };
    // A program that finds the evening written says nothing about it, so its rows tell.
    let rows = |stand: &Stand| {
        let of_evening = |database, table| {
            let question =
                format!("SELECT count(*) FROM {table} WHERE cutoff_s = unixepoch('{NEXT_NOON}')");
            stand.ask(database, &question)
        };
        [
            of_evening("valley/outings/outings.db", "entries"),
            of_evening("valley/forecasts/forecasts.db", "forecasts"),
        ]
    };
    let mut whole = [None; 2];
    let of_stand = |node: &'static str| {
        let all = DATABASES.into_iter();
        all.filter(move |name| node_of(name) == node)
            .collect::<Vec<_>>()
    };
    let mut points = Vec::new();
    for node in ["valley", "edge"] {
        let stand = ready.copy(&format!("writes-of-{node}"));
        let all = of_stand(node);
        let watched: Vec<_> = all
            .iter()
            .map(|database| Kill { database, at: None })
            .collect();
        stand.install_with("next", &watched);
        stand.lab("up", &[]);
        wait_long(&stand, &is_done);
        whole = rows(&stand);
        stand.down();
        let traces = stand.traces();
        for database in all {
            // A thread counts its own writes.
            let mut threads = BTreeMap::new();
            let file = format!("{database}-wal>");
            for (process, (writes, _)) in traces.iter().enumerate() {
                for line in writes.lines().filter(|line| line.contains(&file)) {
                    let thread = line.split(' ').next().unwrap();
                    *threads.entry((process, thread)).or_insert(0_usize) += 1;
                }
            }
            let most = threads.values().max().copied().unwrap_or(0);
            println!("{database}: {most} writes of one thread");
            assert!(most > 0, "{database}");
            let numbers: BTreeSet<_> = [1, most.div_ceil(2), most].into();
            points.extend(numbers.into_iter().map(|number| (database, number)));
        }
    }
    assert!(whole.iter().all(|count| *count > Some(0)), "{whole:?}");
    let killed = Mutex::new(BTreeMap::<&str, usize>::new());
    in_turns(points, |(database, number)| {
        let what = format!("{database}, write {number}");
        let name = format!("write-{}-{number}", database.replace('/', "-"));
        let stand = ready.copy(&name);
        let kill = Kill {
            database,
            at: Some(number),
        };
        stand.install_with("next", std::slice::from_ref(&kill));
        let is_killed = stand.up_to_the_kill(&kill, is_done);
        let how = if is_killed { "killed" } else { "not reached" };
        println!("{what}: {how}");
        *killed.lock().unwrap().entry(database).or_insert(0) += usize::from(is_killed);
        let second = stand.read();
        second.follows(&first, &what);
        stand.install("new");
        stand.up();
        wait_long(&stand, &|stand: &Stand| {
            is_done(stand)
                || rows(stand) == whole
                    && stand.ask("edge/state.db", "SELECT active FROM state") == Some(4)
        });
        stand.shows(4);
        stand.down();
        let third = stand.read();
        third.follows(&second, &what);
        assert_eq!(third.versions, second.versions, "{what}");
        assert!(third.place().through >= first.place().last, "{what}");
        fs::remove_dir_all(&stand.dir).unwrap();
    });
    let killed = killed.into_inner().unwrap();
    println!("killed at work {}", killed.values().sum::<usize>());
    for (database, count) in killed {
        assert!(count > 0, "{database}: no write was the last one");
    }
}

fn wait_long(stand: &Stand, is_done: &impl Fn(&Stand) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(240);
    while !is_done(stand) {
        assert!(Instant::now() < deadline, "{}", stand.log("valley"));
        thread::sleep(Duration::from_millis(200));
    }
}

/// T1 and W1 are switched off without taking the databases back, and later go on.
#[test]
#[ignore = "needs the programs of tools/rollback-check.sh"]
fn experiments_are_switched_off_without_a_rollback() {
    let stand = filled().copy("experiments");
    stand.install("next");
    stand.up();
    stand.wait_for_versions(&filled().read().versions);
    stand.down();
    let first = stand.read();
    experiments(&stand, false);
    stand.link("up");
    stand.up();
    stand.advance(1);
    let hour = "2026-01-01T14:00:00Z";
    stand.wait_for(&format!("forecast of the hut for {hour}: 84 hours"));
    stand.shows(4);
    stand.down();
    let second = stand.read();
    second.follows(&first, "off");
    assert_eq!(second.versions, first.versions);
    let log = stand.log("valley");
    assert!(log.contains("temperature evaluation is off"));
    assert!(log.contains("window evaluation is off"));
    assert!(!log.contains(&format!("candidates of the temperature for {hour}")));
    for (name, rows) in &first.tables {
        if name.0.starts_with("valley/outings/") {
            assert!(second.tables[name] == *rows, "{name:?}");
        }
    }
    let catalog = "valley/catalog/catalog.db";
    assert!(second.count(catalog, "fields") >= first.count(catalog, "fields"));

    // On again: the last hour gets its candidates late, and they say so.
    experiments(&stand, true);
    work_until_the_evening(&stand, 21);
    let log = stand.log("valley");
    assert!(log.contains(&format!(
        "candidates of the temperature for {hour}: 113, late 113"
    )));
    stand.up();
    stand.advance(1);
    stand.wait_for(&format!("candidates of the temperature for {NEXT_NOON}"));
    stand.wait_for(&format!("outings after {NEXT_NOON}: 207 forecasts"));
    wait_for_active(&stand, 5);
    stand.down();
    let third = stand.read();
    third.follows(&second, "on");
    let log = OutingLog::open(&stand.state("valley/outings")).unwrap();
    for evening in [NOON, NEXT_NOON] {
        assert!(log.read(evening.parse().unwrap()).unwrap().len() > 207);
    }
}

/// One node goes to another version, or back, while the other one stays.
#[test]
#[ignore = "needs the programs of tools/rollback-check.sh"]
fn nodes_of_different_versions_work_together() {
    let ways: [(&str, &[(&str, &str)]); 2] = [
        // The databases of these two are the same, the programs and the settings are not.
        ("old", &[("new", "old"), ("old", "new"), ("new", "old")]),
        // The hut goes back alone, then the valley does.
        (
            "next",
            &[("next", "next"), ("next", "new"), ("new", "next")],
        ),
    ];
    in_turns(ways, |(name, pairs)| {
        let stand = filled().copy(&format!("apart-{name}"));
        let mut before = stand.read();
        stand.link("up");
        for (number, (valley, edge)) in (0_u64..).zip(pairs) {
            let what = format!("valley {valley}, hut {edge}");
            stand.up_apart(valley, edge);
            assert!(stand.answer("/").starts_with("HTTP/1.1 200 OK"), "{what}");
            stand.advance(1);
            let hour = format!("2026-01-01T{}:00:00Z", 14 + number);
            let after = hour_of(&stand, 4 + number, &hour);
            after.follows(&before, &what);
            // The measurements go on as well, those of the former pair have arrived.
            let (was, is) = (before.place(), after.place());
            assert!(is.last > was.last, "{what}: {was:?}, then {is:?}");
            assert!(
                is.confirmed >= was.last && is.through >= was.last,
                "{what}: {was:?}, then {is:?}"
            );
            println!("{what}: {is:?}");
            before = after;
        }
    });
}

/// The map with the tab of departures and the one without it have the same state.
#[test]
#[ignore = "needs the programs of tools/rollback-check.sh"]
fn tab_of_departures_comes_and_goes_with_the_settings_of_the_hut() {
    let stand = filled().copy("tab");
    let first = stand.read();
    stand.link("up");
    stand.up_apart("new", "new");
    stand.advance(1);
    let mut before = hour_of(&stand, 4, "2026-01-01T14:00:00Z");
    before.follows(&first, "without the tab");
    let mut answers = None;
    // The settings have come from a program that did not know the key.
    let file = stand.dir.join("config/weather-forecast-edge.yaml");
    let settings = fs::read_to_string(&file).unwrap();
    fs::write(&file, settings.replace("  departures: true\n", "")).unwrap();
    let line = "  min_free_mib: 512\n";
    let on = format!("{line}  departures: true\n");
    for (from, to, has_tab) in [
        (line, line, false),
        (line, &on, true),
        (&on, line, false),
        (line, &on, true),
    ] {
        stand.configure("edge", &[(from, to)]);
        stand.up_apart("new", "new");
        stand.shows(4);
        assert_eq!(stand.answer("/").contains("На время выхода"), has_tab);
        for name in ["departures.js", "summary.js", "departures.css"] {
            let answer = stand.answer(&format!("/assets/{name}"));
            let code = if has_tab { "200 OK" } else { "404 Not Found" };
            assert!(
                answer.starts_with(&format!("HTTP/1.1 {code}\r\n")),
                "{name}"
            );
        }
        let found = published(&stand, 4).answers;
        let wanted = answers.get_or_insert_with(|| found.clone());
        assert!(*wanted == found, "{to}: the answers are not the same");
        stand.down();
        let after = stand.read();
        after.follows(&before, to);
        assert_eq!(after.versions, before.versions);
        before = after;
    }
    stand.up_apart("new", "new");
    stand.advance(1);
    hour_of(&stand, 5, "2026-01-01T15:00:00Z").follows(&before, "with the tab");
}
