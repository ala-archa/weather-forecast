//! Typed physical values and data states. No OS clock, network or SQL here.
//!
//! Every quantity has its own type, so mixing them up does not compile:
//!
//! ```
//! use ala::domain::{Pressure, PressureUnit};
//! fn station(p: Pressure) -> f64 { p.hpa() }
//! station(Pressure::new(669.5, PressureUnit::HPa).unwrap());
//! ```
//!
//! ```compile_fail,E0308
//! use ala::domain::{Pressure, SpeedUnit, WindSpeed};
//! fn station(p: Pressure) -> f64 { p.hpa() }
//! station(WindSpeed::new(5.0, SpeedUnit::MetersPerSecond).unwrap());
//! ```

mod pressure;
mod reading;
mod release;
mod time;
mod wind;

pub use self::pressure::{Pressure, PressureError, PressureUnit};
pub use self::reading::{Gap, Reading};
pub use self::release::{Mode, StreamId, StreamIdError};
pub use self::time::{Interval, TimeError, UtcHour, UtcSecond};
pub use self::wind::{SpeedUnit, WindError, WindFrom, WindSpeed, WindVector};
