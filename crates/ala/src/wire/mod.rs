//! Format of a release, shared by both nodes.

mod fields;
mod planes;

pub use self::fields::{Allowed, FieldSpec, HourField, PlaneField, StaticField, TimeOfValue};
pub use self::planes::{Hour, MISSING, PlaneError, Planes, Static, ValueError};
