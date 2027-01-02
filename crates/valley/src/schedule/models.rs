//! Runs of the models: when they are polled, what may be loaded within the budget and what
//! happens to a run that does not come.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::time;
use url::Url;

use ala::config::{Loaded, ValleySettings, ValleySources};
use ala::domain::{TimeError, UtcInstant, UtcSecond};
use ala::store::{Catalog, Channel, Purpose, SnapshotStore, TrafficError, free_bytes};

use super::{LOOK_PERIOD, Voice, say};
use crate::download::{Downloader, Provider, Route, poll_pause};
use crate::nwp::{
    self, Area, Cost, DWD, FieldError, LeftOut, LoadError, Loader, Now, OPEN_METEO, Plan, Report,
    icon, open_meteo,
};

/// A model writes nothing more when there is less space.
const MIN_FREE_BYTES: u64 = 10_000_000_000;
/// The longest pause after polls that have brought only what cannot be used.
const LONGEST_PAUSE: Duration = Duration::from_secs(2 * 3600);
/// A run is loaded within it, so yesterday's one has left the budget by then.
const LOAD_S: i64 = 3600;
const DAY_S: i64 = 24 * 3600;
/// After the first poll. The windows cost a thousandth of the whole files, so they may be a
/// little later.
const WINDOW_PATIENCE_S: i64 = 3600;
const GB: f64 = 1e9;
const AIFS_BYTES: u64 = 192_500_000;

/// Fields of a source that are taken or left out together, for all leads and members.
pub struct Portion {
    /// When the budget is short, the largest one goes first. Zero never does.
    pub rank: u8,
    /// Empty if it is all of the source.
    pub fields: LeftOut,
    /// Of one run, until its indexes tell better.
    pub bytes: u64,
}

/// A source as `nwp/sources.yaml` describes its schedule.
pub struct Model {
    pub source: &'static str,
    provider: &'static str,
    run_period_h: u8,
    /// After the start of the run.
    first_poll_min: u16,
    /// Has to have the same run first.
    after: Option<&'static str>,
    /// The smallest rank first.
    pub portions: &'static [Portion],
}

const fn whole(rank: u8, bytes: u64) -> Portion {
    Portion {
        rank,
        fields: &[],
        bytes,
    }
}

/// Those of one provider are polled in this order. The bytes are those of the table in
/// `nwp/NWP.md`, divided by the runs of a day. The share of a portion is that of its
/// requests. The last portion of GEFS is that of the run of 2027-01-01T00:00:00Z.
pub static MODELS: [Model; 7] = [
    Model {
        source: "ifs025",
        provider: "ecmwf",
        run_period_h: 6,
        first_poll_min: 360,
        after: None,
        portions: &[whole(0, 502_500_000)],
    },
    Model {
        source: "ifs_ens025",
        provider: "ecmwf",
        run_period_h: 12,
        first_poll_min: 425,
        after: Some("ifs025"),
        portions: &[
            Portion {
                rank: 1,
                fields: &["tp"],
                bytes: 960_000_000,
            },
            Portion {
                rank: 3,
                fields: &["2t", "10u", "10v", "10fg"],
                bytes: 3_840_000_000,
            },
        ],
    },
    aifs(&[whole(5, AIFS_BYTES)]),
    Model {
        source: "gfs025",
        provider: "aws_noaa",
        run_period_h: 6,
        first_poll_min: 215,
        after: None,
        portions: &[whole(0, 1_915_000_000)],
    },
    Model {
        source: "gefs025",
        provider: "aws_noaa",
        run_period_h: 12,
        first_poll_min: 240,
        after: None,
        portions: &[
            Portion {
                rank: 1,
                fields: &["APCP"],
                bytes: 656_000_000,
            },
            Portion {
                rank: 3,
                fields: &["TMP", "UGRD", "VGRD"],
                bytes: 2_450_000_000,
            },
        ],
    },
    Model {
        source: icon::SOURCE,
        provider: DWD,
        run_period_h: 6,
        first_poll_min: 155,
        after: None,
        portions: &[
            Portion {
                rank: 0,
                fields: &[
                    "T_2M",
                    "RELHUM_2M",
                    "PS",
                    "U_10M",
                    "V_10M",
                    "TOT_PREC",
                    "CLCT",
                ],
                bytes: 2_191_000_000,
            },
            // The only one that the specification calls additional.
            Portion {
                rank: 4,
                fields: &["VMAX_10M"],
                bytes: 354_000_000,
            },
        ],
    },
    Model {
        source: open_meteo::SOURCE,
        provider: OPEN_METEO,
        run_period_h: 6,
        first_poll_min: 335,
        after: None,
        portions: &[whole(0, 1_000_000)],
    },
];

/// AIFS with a voice on the map. Then it goes after everything that holds fields the map does
/// not need, and before the precipitation of the ensembles: that one has no replacement, and
/// the temperature still has IFS.
pub static AIFS_WITH_VOICE: Model = aifs(&[whole(2, AIFS_BYTES)]);

const fn aifs(portions: &'static [Portion]) -> Model {
    Model {
        source: "aifs025",
        provider: "ecmwf",
        run_period_h: 6,
        first_poll_min: 295,
        after: None,
        portions,
    }
}

/// The ensembles without the wind of their members. Of their second portions this is what
/// the run of 2027-01-01T00:00:00Z had.
pub static WINDLESS: [Model; 2] = [
    Model {
        source: "ifs_ens025",
        provider: "ecmwf",
        run_period_h: 12,
        first_poll_min: 425,
        after: Some("ifs025"),
        portions: &[
            Portion {
                rank: 1,
                fields: &["tp"],
                bytes: 960_000_000,
            },
            Portion {
                rank: 3,
                fields: &["2t", "10fg"],
                bytes: 1_540_000_000,
            },
        ],
    },
    Model {
        source: "gefs025",
        provider: "aws_noaa",
        run_period_h: 12,
        first_poll_min: 240,
        after: None,
        portions: &[
            Portion {
                rank: 1,
                fields: &["APCP"],
                bytes: 656_000_000,
            },
            Portion {
                rank: 3,
                fields: &["TMP"],
                bytes: 770_000_000,
            },
        ],
    },
];

impl Model {
    fn period_s(&self) -> i64 {
        i64::from(self.run_period_h) * 3600
    }

    fn delay_s(&self) -> i64 {
        i64::from(self.first_poll_min) * 60
    }

    /// The latest run that is worth polling at this time.
    pub fn newest(&self, now: UtcInstant) -> Result<UtcSecond, TimeError> {
        let latest = now.second().unix() - self.delay_s();
        UtcSecond::from_unix(latest - latest.rem_euclid(self.period_s()))
    }

    /// When the run after the newest one is polled for the first time.
    fn next(&self, now: UtcInstant) -> Result<UtcSecond, TimeError> {
        self.newest(now)?
            .checked_add(self.period_s() + self.delay_s())
    }

    /// First polls of the runs that have to be here within a day.
    fn coming(&self, now: UtcInstant) -> Result<Vec<UtcSecond>, TimeError> {
        let first = self.next(now)?.unix();
        let end = now.second().unix() + DAY_S - LOAD_S;
        let step = usize::from(self.run_period_h) * 3600;
        (first..=end)
            .step_by(step)
            .map(UtcSecond::from_unix)
            .collect()
    }
}

pub fn switched_on(sources: &ValleySources) -> Vec<&'static Model> {
    let is_on = |one: &&Model| match one.source {
        "gfs025" => sources.gfs025,
        "icon13" => sources.icon13,
        "ifs025" => sources.ifs025,
        "ifs_o1280" => sources.ifs_o1280,
        "gefs025" => sources.gefs025,
        "ifs_ens025" => sources.ifs_ens025,
        "aifs025" => sources.aifs025,
        _ => false,
    };
    let adjusted = |model: &'static Model| {
        if model.source == AIFS_WITH_VOICE.source && sources.aifs_temperature {
            return &AIFS_WITH_VOICE;
        }
        let other = WINDLESS.iter().find(|one| one.source == model.source);
        other.filter(|_| !sources.ensemble_wind).unwrap_or(model)
    };
    MODELS.iter().filter(is_on).map(adjusted).collect()
}

/// Loaders of a source, one for every host that has its files.
pub enum Source {
    Grib(Vec<Arc<Loader>>),
    Icon(Vec<Arc<icon::Loader>>),
    OpenMeteo(Vec<open_meteo::Loader>),
}

/// What the ways of all providers have in common.
pub struct Shared {
    pub models: Vec<&'static Model>,
    pub downloader: Arc<Downloader>,
    pub now: Now,
    pub root: PathBuf,
    pub min_free_bytes: u64,
    pub nwp_bps: u64,
    /// The newest run of a source that is here as a whole.
    pub complete: Mutex<BTreeMap<&'static str, UtcSecond>>,
}

impl Shared {
    fn complete(&self) -> MutexGuard<'_, BTreeMap<&'static str, UtcSecond>> {
        // Every change is a single assignment.
        self.complete.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Tells whether bytes may be taken now without taking them from anything of a smaller
    /// rank that comes within a day. After it these bytes are free again.
    ///
    /// The bytes hold the better fields of the same run already.
    pub fn fits(
        &self,
        now: UtcInstant,
        own: &str,
        rank: u8,
        bytes: u64,
    ) -> Result<bool, Box<dyn Error>> {
        let mut wanted = Vec::new();
        for model in &self.models {
            let bytes = model.portions.iter().filter(|one| one.rank < rank);
            let bytes: u64 = bytes.map(|one| one.bytes).sum();
            if bytes == 0 {
                continue;
            }
            let newest = model.newest(now)?;
            if model.source != own && self.complete().get(model.source) < Some(&newest) {
                wanted.push((now.second(), bytes));
            }
            wanted.extend(model.coming(now)?.into_iter().map(|at| (at, bytes)));
        }
        wanted.sort_unstable();
        let traffic = self.downloader.traffic();
        let left = |at: UtcSecond| {
            let at = at.checked_add(LOAD_S)?.into();
            Ok::<_, Box<dyn Error>>(traffic.left(at, Channel::Nwp, Purpose::Data)?)
        };
        let mut taken = bytes;
        if taken > left(now.second())? {
            return Ok(false);
        }
        for (at, bytes) in wanted {
            taken += bytes;
            if taken > left(at)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn spent_since(&self, provider: &str, since: UtcInstant) -> Result<u64, TrafficError> {
        self.downloader.traffic().spent_since(provider, since)
    }
}

/// How a poll has ended.
#[derive(Debug, Default)]
pub struct Outcome {
    pub new: usize,
    pub is_complete: bool,
    /// Something is not published yet.
    pub is_early: bool,
    /// What was published did not come, or not all of it can be used.
    pub problem: Option<String>,
    /// The rest was not even asked for.
    is_stopped: bool,
    /// Another host with the same files may help.
    is_of_host: bool,
    /// The provider or the budget has told when to come again.
    poll_after: Option<Duration>,
}

impl Outcome {
    fn problem(problem: impl fmt::Display) -> Self {
        Self {
            problem: Some(problem.to_string()),
            is_stopped: true,
            ..Self::default()
        }
    }

    fn early() -> Self {
        Self {
            is_early: true,
            ..Self::default()
        }
    }
}

impl From<LoadError> for Outcome {
    fn from(error: LoadError) -> Self {
        match error {
            LoadError::Unpublished => Self::early(),
            error => Self {
                is_of_host: error.is_of_host(),
                poll_after: error.poll_after(),
                ..Self::problem(error)
            },
        }
    }
}

impl From<open_meteo::LoadError> for Outcome {
    fn from(error: open_meteo::LoadError) -> Self {
        let poll_after = match &error {
            open_meteo::LoadError::Download { source, .. } => source.poll_after,
            _ => None,
        };
        Self {
            poll_after,
            ..Self::problem(error)
        }
    }
}

impl From<Report> for Outcome {
    fn from(report: Report) -> Self {
        let is_complete = report.is_complete();
        let is_early = !report.unpublished_from.is_empty();
        let is_of_host = report.is_of_host();
        let mut problems = Vec::new();
        if let Some(first) = report.failures.first() {
            let count = report.failures.len();
            let (lead_h, field, reason) = (first.lead_h, &first.field, &first.reason);
            problems.push(format!(
                "{count} failures, the first at +{lead_h} h with {field}: {reason}"
            ));
        }
        if report.rejected > 0 {
            problems.push(format!("{} fields are rejected", report.rejected));
        }
        let mut outcome = Self::default();
        if let Some(error) = report.stopped {
            outcome = error.into();
            problems.extend(outcome.problem.take());
        }
        Self {
            new: report.new,
            is_complete,
            is_early,
            problem: (!problems.is_empty()).then(|| problems.join("; ")),
            is_of_host,
            ..outcome
        }
    }
}

/// A source with what is known about its last polls.
pub struct Watch {
    pub model: &'static Model,
    pub source: Source,
    /// The run of the last poll and the time of the next one.
    polled: Option<(UtcSecond, UtcInstant)>,
    /// Polls in a row that have brought nothing but the same problem.
    vain: u32,
    voice: Voice,
}

impl Watch {
    pub fn new(model: &'static Model, source: Source) -> Self {
        Self {
            model,
            source,
            polled: None,
            vain: 0,
            voice: Voice::default(),
        }
    }

    fn is_due(&self, now: UtcInstant, shared: &Shared, seen: Option<UtcSecond>) -> bool {
        let Ok(newest) = self.model.newest(now) else {
            return false;
        };
        let is_here = shared.complete().get(self.model.source) >= Some(&newest);
        let is_ready = self.model.after.is_none_or(|after| {
            seen >= Some(newest) || shared.complete().get(after) >= Some(&newest)
        });
        let is_time = self
            .polled
            .is_none_or(|(run, next)| run < newest || next <= now);
        !is_here && is_ready && is_time
    }

    /// Polls the newest run, and the one before it while the newest one is not published.
    /// At the time of the turn a more important source needs the provider.
    async fn poll(
        &mut self,
        now: UtcInstant,
        turn: Option<UtcSecond>,
        shared: &Shared,
    ) -> Result<Outcome, TimeError> {
        let source = self.model.source;
        let run = self.model.newest(now)?;
        let before = run.checked_add(-self.model.period_s())?;
        if self.polled.is_none_or(|(last, _)| last < run) {
            self.vain = 0;
        }
        self.polled = Some((run, now));
        // Then the next run is due, and this one is worth less than it.
        let end = self.model.next(now)?;
        let until = |at: UtcSecond| {
            Duration::from_secs(
                (at.unix() - now.second().unix())
                    .try_into()
                    .unwrap_or_default(),
            )
        };
        let left = until(end);
        let work = async {
            let mut outcome = self.attempt(run, left, shared).await;
            if outcome.is_early && shared.complete().get(source) < Some(&before) {
                let earlier = self.attempt(before, left, shared).await;
                if earlier.is_complete {
                    shared.complete().insert(source, before);
                }
                let problem = earlier.problem;
                let problem = problem.map(|one| format!("the run of {before}: {one}"));
                outcome.problem = outcome.problem.or(problem);
            }
            outcome
        };
        let is_turn = turn.is_some_and(|turn| turn < end);
        let limit = turn.map_or(left, |turn| until(turn).min(left));
        let Ok(outcome) = time::timeout(limit, work).await else {
            if is_turn {
                // It goes on after that source.
                return Ok(Outcome::early());
            }
            let outcome = Outcome::problem("it has not come before the next run");
            self.say(run, &outcome);
            return Ok(outcome);
        };
        self.say(run, &outcome);
        if outcome.is_complete {
            shared.complete().insert(source, run);
        }
        let is_hopeful = outcome.new > 0 || outcome.is_early || outcome.poll_after.is_some();
        let is_vain = outcome.problem.is_some() && !is_hopeful;
        self.vain = if is_vain { self.vain + 1 } else { 0 };
        let pause = poll_pause() * 2_u32.pow(self.vain.saturating_sub(1).min(4));
        let pause = pause.min(LONGEST_PAUSE);
        let pause = pause.max(outcome.poll_after.unwrap_or_default());
        let next = (shared.now)().unwrap_or(now).checked_add(pause)?;
        self.polled = Some((run, next));
        Ok(outcome)
    }

    fn say(&mut self, run: UtcSecond, outcome: &Outcome) {
        let mut text = match outcome {
            Outcome {
                is_complete: true, ..
            } => format!("the run of {run} is here"),
            Outcome { is_early: true, .. } => format!("the run of {run} is not all published yet"),
            _ => format!("the run of {run} is not whole"),
        };
        if let Some(problem) = &outcome.problem {
            text += &format!(": {problem}");
        }
        self.voice.say(self.model.source, text);
    }

    /// Loads what is left of a run, from another host if the first one does not work.
    async fn attempt(&self, run: UtcSecond, left: Duration, shared: &Shared) -> Outcome {
        match free_bytes(&shared.root) {
            Ok(free) if free >= shared.min_free_bytes => {}
            Ok(free) => {
                return Outcome::problem(format!("only {:.1} GB of space are left", gb(free)));
            }
            Err(error) => return Outcome::problem(error),
        }
        match &self.source {
            Source::Grib(hosts) => {
                self.first_good(run, left, shared, hosts.iter().map(Files::Grib))
                    .await
            }
            Source::Icon(hosts) => {
                self.first_good(run, left, shared, hosts.iter().map(Files::Icon))
                    .await
            }
            Source::OpenMeteo(ways) => {
                let tell = |text| say(self.model.source, text);
                match open_meteo::load(ways, run, tell).await {
                    Ok(report) => report.into(),
                    Err(open_meteo::LoadError::Unavailable) => Outcome::early(),
                    Err(error) => error.into(),
                }
            }
        }
    }

    /// Every next host is asked only for what the others have not given.
    async fn first_good(
        &self,
        run: UtcSecond,
        left: Duration,
        shared: &Shared,
        hosts: impl Iterator<Item = Files<'_>>,
    ) -> Outcome {
        let mut outcome = Outcome::default();
        for files in hosts {
            let new = outcome.new;
            let is_window = files.is_window();
            outcome = self.load(run, left, shared, files).await;
            outcome.new += new;
            let is_enough = if is_window {
                // It belongs to another provider, so its pauses are not those of the whole
                // files either. They also wait a little for the service.
                let is_awaited = outcome.is_early && !self.is_late(run, shared);
                outcome.is_complete || outcome.problem.is_none() && is_awaited
            } else {
                !outcome.is_of_host
            };
            if is_enough {
                break;
            }
            if is_window {
                let reason = outcome.problem.as_deref().unwrap_or("it is late");
                let text = format!("the whole files of {run} replace its windows: {reason}");
                say(self.model.source, text);
            }
        }
        outcome
    }

    /// Whether everything of a run should have been published long ago.
    fn is_late(&self, run: UtcSecond, shared: &Shared) -> bool {
        let end = run.unix() + self.model.delay_s() + WINDOW_PATIENCE_S;
        (shared.now)().is_none_or(|now| now.second().unix() >= end)
    }

    async fn load(
        &self,
        run: UtcSecond,
        left: Duration,
        shared: &Shared,
        files: Files<'_>,
    ) -> Outcome {
        let plan = match files.plan(run).await {
            Ok(plan) => plan,
            Err(FieldError::Stop(error)) => return error.into(),
            Err(FieldError::Broken(url, failed)) => {
                let source = Box::new(failed);
                return LoadError::Download { url, source }.into();
            }
            // The load looks at every file and tells more.
            Err(_) => None,
        };
        if plan.as_ref().is_some_and(|plan| plan.fields.is_empty()) {
            return Outcome {
                is_complete: true,
                ..Outcome::default()
            };
        }
        let Some(started) = (shared.now)() else {
            return LoadError::Clock.into();
        };
        let (left_out, asked) = match self.choose(started, plan.as_ref(), shared) {
            Ok(chosen) => chosen,
            Err(error) => return Outcome::problem(error),
        };
        let refused = (!left_out.is_empty()).then(|| {
            let fields: Vec<&str> = left_out.iter().flat_map(|one| one.names()).collect();
            let fields = fields.join(", ");
            format!("no place in the budget of 24 hours for {fields}")
        });
        let mut outcome = Outcome::default();
        if left_out.len() < self.model.portions.len() {
            if plan.is_some() {
                self.announce(run, left, asked, shared);
            }
            // There are never more than two portions.
            let fields = left_out.first().map_or(&[][..], |one| one.fields);
            outcome = match files.load(run, fields).await {
                Ok(report) => report.into(),
                Err(error) => error.into(),
            };
            let spent = shared.spent_since(files.provider(), started);
            if let (true, Ok(spent)) = (outcome.new > 0, spent) {
                let new = outcome.new;
                let text = format!("{new} new fields of {run}, {:.3} GB have come", gb(spent));
                say(self.model.source, text);
            }
        }
        if let Some(refused) = refused {
            outcome.is_complete = false;
            outcome.problem = Some(match outcome.problem {
                Some(problem) => format!("{refused}; {problem}"),
                None => refused,
            });
            // Bytes leave the window, that is what this waits for.
            outcome.poll_after = outcome.poll_after.or(Some(poll_pause()));
        }
        outcome
    }

    /// Portions that the budget has no place for, and the cost of the others.
    fn choose(
        &self,
        now: UtcInstant,
        plan: Option<&Plan>,
        shared: &Shared,
    ) -> Result<(Vec<&'static Portion>, Cost), Box<dyn Error>> {
        let (mut left_out, mut asked) = (Vec::new(), Cost::default());
        for portion in self.model.portions {
            let cost = plan.map_or(Cost::default(), |plan| portion.cost(plan));
            // What the index does not know is not free.
            let is_unknown = plan.is_none() || cost.requests > 0 && cost.bytes == 0;
            let bytes = if is_unknown {
                portion.bytes
            } else {
                cost.bytes
            };
            let is_free = portion.rank == 0 || bytes == 0;
            if is_free || shared.fits(now, self.model.source, portion.rank, asked.bytes + bytes)? {
                asked.requests += cost.requests;
                asked.bytes += cost.bytes;
            } else {
                left_out.push(portion);
            }
        }
        Ok((left_out, asked))
    }

    /// Tells the plan and whether there is time enough for it.
    fn announce(
        &self,
        run: UtcSecond,
        left: Duration,
        Cost { requests, bytes }: Cost,
        shared: &Shared,
    ) {
        let (_, starts_per_second) = nwp::limits(self.model.provider);
        let fastest = (requests / u64::from(starts_per_second)).max(bytes * 8 / shared.nwp_bps);
        let place = (shared.now)().and_then(|now| {
            let traffic = shared.downloader.traffic();
            traffic.left(now, Channel::Nwp, Purpose::Data).ok()
        });
        let place = place.map_or("unknown".to_owned(), |place| format!("{:.3} GB", gb(place)));
        let late = if Duration::from_secs(fastest) > left {
            ", it will not come before the next run"
        } else {
            ""
        };
        let text = format!(
            "{requests} requests for {:.3} GB of {run}, at least {fastest} s, \
             left in the budget: {place}{late}",
            gb(bytes)
        );
        say(self.model.source, text);
    }
}

fn gb(bytes: u64) -> f64 {
    bytes as f64 / GB
}

impl Portion {
    fn names(&self) -> Vec<&'static str> {
        if self.fields.is_empty() {
            vec!["all fields"]
        } else {
            self.fields.to_vec()
        }
    }

    /// Requests and bytes that a plan has for it.
    fn cost(&self, plan: &Plan) -> Cost {
        let mut sum = Cost::default();
        for (name, cost) in &plan.fields {
            if self.fields.is_empty() || self.fields.contains(name) {
                sum.requests += cost.requests;
                sum.bytes += cost.bytes;
            }
        }
        sum
    }
}

/// Files of a run at one host.
enum Files<'a> {
    Grib(&'a Arc<Loader>),
    Icon(&'a Arc<icon::Loader>),
}

impl Files<'_> {
    fn is_window(&self) -> bool {
        match self {
            Self::Grib(loader) => loader.is_window(),
            Self::Icon(_) => false,
        }
    }

    fn provider(&self) -> &str {
        match self {
            Self::Grib(loader) => loader.provider(),
            Self::Icon(loader) => loader.provider(),
        }
    }

    async fn plan(&self, run: UtcSecond) -> Result<Option<Plan>, FieldError> {
        match self {
            Self::Grib(loader) => loader.plan(run).await,
            Self::Icon(loader) => icon::plan(loader, run).await,
        }
    }

    async fn load(&self, run: UtcSecond, left_out: LeftOut) -> Result<Report, LoadError> {
        match self {
            Self::Grib(loader) => loader.load_without(run, left_out).await,
            Self::Icon(loader) => icon::load_without(loader, run, left_out).await,
        }
    }
}

/// Sources of one provider, one after another.
pub struct Lane {
    pub watches: Vec<Watch>,
    pub shared: Arc<Shared>,
    /// Newest runs of the sources that await no more files.
    pub settled: BTreeMap<&'static str, UtcSecond>,
}

impl Lane {
    pub async fn run(mut self) {
        loop {
            if self.step().await.is_none() {
                time::sleep(LOOK_PERIOD).await;
            }
        }
    }

    /// Polls the first source that is due.
    pub async fn step(&mut self) -> Option<(&'static str, Outcome)> {
        let now = (self.shared.now)()?;
        let (shared, settled) = (&self.shared, &self.settled);
        let index = self.watches.iter().position(|one| {
            let seen = one.model.after.and_then(|name| settled.get(name));
            one.is_due(now, shared, seen.copied())
        })?;
        let (before, others) = self.watches.split_at_mut(index);
        let turn = before.iter().filter_map(|one| one.model.next(now).ok());
        let turn = turn.min();
        let watch = others.first_mut()?;
        let source = watch.model.source;
        let outcome = watch.poll(now, turn, shared).await.ok()?;
        // Whatever is still absent then will not come, others need not wait for it.
        let is_final = outcome.is_complete || !outcome.is_early && !outcome.is_stopped;
        if let (true, Some((run, _))) = (is_final, watch.polled) {
            self.settled.insert(source, run);
        }
        Some((source, outcome))
    }
}

/// Opens everything that the sources need. Those of one provider share its limits.
pub fn lanes(
    config: &Loaded<ValleySettings>,
    models: &[&'static Model],
    downloader: &Arc<Downloader>,
    now: &Now,
) -> Result<Vec<Lane>, Box<dyn Error>> {
    let (root, mode) = (&config.node.root, config.node.mode);
    let shared = Arc::new(Shared {
        models: models.to_vec(),
        downloader: Arc::clone(downloader),
        now: Arc::clone(now),
        root: root.clone(),
        min_free_bytes: MIN_FREE_BYTES,
        nwp_bps: u64::from(config.node.network.nwp_mbit_s) * 1_000_000,
        complete: Mutex::default(),
    });
    let area = Area::of(config.project.area.grid())?;
    let mut lanes: BTreeMap<&str, (Arc<Provider>, Vec<Watch>)> = BTreeMap::new();
    for model in models {
        let lane = lanes.entry(model.provider);
        let (provider, watches) =
            lane.or_insert_with(|| (nwp::provider(model.provider), Vec::new()));
        let route = |base: &str| {
            Ok::<_, url::ParseError>(Route {
                downloader: Arc::clone(downloader),
                provider: Arc::clone(provider),
                base: Url::parse(base)?,
            })
        };
        let sources = &config.node.sources;
        let store = || SnapshotStore::open(root, mode);
        let catalog = || Catalog::open(root, mode);
        let now = || Arc::clone(now);
        let source = match nwp::product(model.source) {
            Some(product) => {
                let ways = (downloader, &*provider);
                let open = || Ok((store()?, catalog()?));
                Source::Grib(nwp::loaders(sources, (product, area), ways, open, &now())?)
            }
            None if model.source == icon::SOURCE => {
                let mut hosts = Vec::new();
                for base in nwp::icon_bases(&sources.mirrors) {
                    let loader = icon::loader(route(&base)?, area, store()?, catalog()?, now())?;
                    hosts.push(Arc::new(loader));
                }
                Source::Icon(hosts)
            }
            None => {
                let ways = (downloader, &*provider);
                let open = || Ok((store()?, catalog()?));
                let place = config.project.station.location();
                Source::OpenMeteo(open_meteo::loaders(sources, place, ways, open, &now())?)
            }
        };
        watches.push(Watch::new(model, source));
    }
    let lanes = lanes.into_values().map(|(_, watches)| Lane {
        watches,
        shared: Arc::clone(&shared),
        settled: BTreeMap::new(),
    });
    Ok(lanes.collect())
}
