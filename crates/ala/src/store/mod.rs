//! Local state: history of records and durable files.

pub(crate) mod files;
mod ledger;
mod snapshots;

pub use self::ledger::{Admission, Ledger, LedgerError};
pub use self::snapshots::{SnapshotStore, StoreError};
