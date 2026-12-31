//! Which products of Meteosat over the Indian Ocean belong to one scan.
//!
//! Only the catalog of EUMETSAT is open, its numbers need an account that we do not have.
//! An entry of the catalog tells that a product exists and nothing of what it holds: its
//! time of the update is not the time when the numbers are ready.

use thiserror::Error;

use crate::domain::{UtcInstant, UtcSecond};

/// A new scan starts so often.
const CYCLE_S: i64 = 900;
const NANOS: i128 = 1_000_000_000;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IodcError {
    #[error("{0} is not a known product of Meteosat over the Indian Ocean")]
    Unknown(String),
    #[error("the scan of {0} does not fit into its cycle")]
    Interval(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum IodcProduct {
    Radiances,
    CloudMask,
    /// Only the top. The base of a cloud does not follow from it.
    CloudTop,
}

/// The same for the products of one scan, their own times differ.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Cycle {
    /// Like `MSG2`.
    pub satellite: String,
    pub nominal: UtcSecond,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IodcEntry {
    pub product: IodcProduct,
    pub cycle: Cycle,
}

/// Reads an entry of the catalog. The interval of the scan is taken from its metadata,
/// the time in the identifier may be that of the end.
pub fn iodc_entry(
    collection: &str,
    id: &str,
    (start, end): (UtcInstant, UtcInstant),
) -> Result<IodcEntry, IodcError> {
    let unknown = || IodcError::Unknown(id.to_owned());
    let (product, mark) = match collection {
        "EO:EUM:DAT:MSG:HRSEVIRI-IODC" => (IodcProduct::Radiances, "-SEVI-MSG15-"),
        "EO:EUM:DAT:MSG:CLM-IODC" => (IodcProduct::CloudMask, "-SEVI-MSGCLMK-"),
        "EO:EUM:DAT:MSG:CTH-IODC" => (IodcProduct::CloudTop, "-SEVI-MSGCLTH-"),
        _ => return Err(unknown()),
    };
    let (satellite, _) = id.split_once(mark).ok_or_else(unknown)?;
    if !satellite.starts_with("MSG") {
        return Err(unknown());
    }
    let wrong = || IodcError::Interval(id.to_owned());
    let second = start.second();
    let since = second.unix().rem_euclid(CYCLE_S);
    let nominal = second.checked_add(-since).map_err(|_| wrong())?;
    let length = end.nanos_since(nominal.into());
    if end < start || length > i128::from(CYCLE_S) * NANOS {
        return Err(wrong());
    }
    Ok(IodcEntry {
        product,
        cycle: Cycle {
            satellite: satellite.to_owned(),
            nominal,
        },
    })
}
