//! Pure calculations of the forecast. No OS clock, network or SQL here.
//!
//! Heights are in metres above sea level, temperatures in °C, vapour pressure
//! in hPa. What is not known is `None`, it is never replaced by a number.

mod alarms;
mod blend;
mod chances;
mod change;
mod choice;
mod cold;
mod cold_rain;
mod column;
mod comparison;
mod delay;
mod drift;
mod facts;
mod fading;
mod forecast;
mod gap;
mod ground;
mod humidity;
mod imerg;
mod interval;
mod learned;
mod limits;
mod moment;
mod morning;
mod place;
mod profile;
mod rain;
mod rain_training;
mod relief;
mod scenarios;
mod score;
mod shift;
mod snow;
mod source;
pub mod stations;
mod sums;
pub mod surface;
mod wind;
mod window;
mod withheld;

pub use self::alarms::{AlarmDay, Alarms, Counts, Detection};
pub use self::blend::{Absent, Blend, Voice};
pub use self::chances::{Chances, Votes};
pub(crate) use self::chances::{is_cold, is_wind};
pub use self::change::{
    Change, NoShare, PairKey, Planned, Target, Transition, Withdrawal, first_signal, transitions,
};
pub use self::choice::{
    Review, SimpleScores, choose_by_score, choose_date, is_refused, review, saved_outings,
};
pub use self::cold::{COLD_C, ColdCase, Risk, Spell, cold_risk, cold_spells};
pub use self::cold_rain::ColdRain;
pub(crate) use self::cold_rain::is_freezing;
pub use self::column::{
    Column, ColumnError, Estimate, Level, Local, Missing, Surface, Vapour, geopotential_height,
};
pub use self::comparison::{
    Bin, Brier, Conclusion, DayCase, DayCases, DayPair, Episode, EpisodeMisses, EpisodeScore,
    HitChange, MAIN_CUT, Shortage, Signals, Trial, Verdict, Violation, bins, data_shortages,
    day_pairs, episodes, found_at_quota, judge,
};
pub use self::delay::{Onset, either_independent, is_second_better};
pub use self::drift::{Drift, DriftWay, PastError, drifts};
pub use self::facts::at_least;
pub use self::fading::{SLICES, faded, median, short_error};
pub use self::forecast::{
    GustVoice, HourAir, Inflow, Inputs, LevelSeries, Line, ModelRun, Node, OverRelief, PointHour,
    Spot,
};
pub use self::gap::Remembered;
pub use self::ground::{Areas, CLASSES, ClassError, ClassMap, Ground, GroundState, Seen};
pub use self::humidity::{Humidity, relative_humidity, saturation, wet_bulb};
pub use self::imerg::{HalfHour, ImergSeries, Water, water_of_hour};
pub use self::interval::{
    NoPart, Part, Total, amount_over, gust_of_hour, round_together, share, spread,
};
pub use self::learned::{Correction, Learned, Outcome, PastPair, learned};
pub use self::limits::is_signal;
pub use self::moment::{Interpolated, Moment, Series, value_at};
pub use self::morning::{Afternoon, is_in_time};
pub use self::place::{Control, Outline, PlaceFacts, Slope, Variant, drop_m, light, upwind_ice};
pub use self::profile::{Profile, ProfileError, ProfileLevel, Unusable};
pub use self::rain::{RainFit, RegionChances, mark_weight};
pub use self::rain_training::{RainDay, RainTrainingError, TrainedRain, train_rain};
pub use self::relief::{Anchor, Relief, ReliefError};
pub use self::scenarios::{
    EnsembleRun, EnsembleVoice, Ensembles, HourScenarios, Member, PointScenarios, Scenarios,
    Thresholds,
};
pub use self::score::{Case, Errors, Lead, Period, SampleKind, Score, score};
pub use self::shift::{ModelAir, Shift, Shifted, Unshifted, shifted};
pub use self::snow::{Crossing, phase};
pub use self::source::{
    Footprint, Grid, Mix, NodePart, SourceColumn, SourceNode, SourceRun, Told, Untold, told,
};
pub use self::sums::{NoSum, SumForecast, WindowSums};
pub use self::wind::{Gust, GustKind, chill, published_gust};
pub use self::window::{
    Loss, MEMBERS, Outing, Run, Sample, Samples, Window, comparable, fixed_run, latest_run,
    trajectories,
};
pub use self::withheld::{
    ErrorSizes, NotRestored, Restorations, Restored, WITHHELD, WindError, restore,
};
