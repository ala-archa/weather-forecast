//! Adapters that turn external data into records, and checks of that data.

mod checks;
mod decode;
mod demo;
mod drift;
mod ensembles;
mod excerpt;
mod iodc;
pub mod isoc;
mod label;
mod last_hour;
mod local;
mod local_facts;
mod models;
mod observer;
mod outing;
mod profile;
mod rain_fits;
mod rain_trial;
mod thermometer;
mod truth;
mod viirs;
pub mod wis2;

pub use self::checks::{LOOKBACK, Suspicions, check_jumps, check_stuck, check_temperature};
pub use self::decode::{DecodeError, Decoder};
pub use self::demo::DemoDecoder;
pub use self::drift::{DriftPlace, past_errors};
pub use self::ensembles::{ENSEMBLE_FIELDS, EnsembleFields};
pub use self::excerpt::Excerpt;
pub use self::iodc::{Cycle, IodcEntry, IodcError, IodcProduct, iodc_entry};
pub use self::label::{
    HUT, HUT_TEMPERATURE, HUT_TEMPERATURE_LIMITS, HUT_TEMPERATURE_UNIT, Label, LabelError,
    QC_VERSION, hourly_label, is_strict, label_window,
};
pub use self::last_hour::{LastHour, Slice, last_hour, last_hour_window};
pub use self::local::{LocalError, LocalItem, LocalSource};
pub use self::local_facts::{ColdStep, Fact, LOCAL_FACTS_VERSION, cold_fact, wind_fact};
pub use self::models::{
    Arrivals, Choice, Leads, MODELS, ModelFields, Models, Quantity, ReadModelsError, RunOrigin,
    Wanted, read_models,
};
pub use self::observer::{
    OBSERVER_VERSION, StormRule, StormSignal, WeatherCodes, cold_and_wet_marks, is_called_off,
    is_cold_and_wet,
};
pub use self::outing::{
    Absence, Difference, EnsembleId, Found, IFS_ENSEMBLE, IFS_GRID, Kept, Lost, OutingError,
    OutingInputs, OutingQuantity, Role, Row, Support,
};
pub use self::profile::{
    AIFS_COLUMN, ColumnFields, GFS_COLUMN, IFS_COLUMN, ReadProfileError, read_profile,
    restore_levels,
};
pub use self::rain_fits::{
    ChosenFit, Entry as FitEntry, FitKey, FitSet, FitSetError, NoFit, RunChoice, WaterUnit,
};
pub use self::rain_trial::{
    ALGORITHM, CONTROL, LogCheck, RainRow, RainTrial, RainTrialError, RainTrialResult, rows_digest,
};
pub use self::thermometer::{AIFS, SourceRuns, Thermometer, read_source, thermometers};
pub use self::truth::{
    Availability, ControlPoint, Measure, Refusal, Truth, availability, control_points,
    temperatures, water_window, waters,
};
pub use self::viirs::{
    Area, Field, GranuleName, LATITUDE, LONGITUDE, Place, Product, Satellite, Sight, ViirsError,
    Window,
};
