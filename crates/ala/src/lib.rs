//! Logic shared by the `valley` server and the `edge` node.
//!
//! Native decoders and geospatial libraries must not be linked here:
//! they belong to the `valley` crate only.

pub mod clock;
pub mod config;
pub mod core;
pub mod domain;
pub mod geo;
pub mod ingest;
pub mod node;
pub mod store;
pub mod tls;
pub mod wire;

/// Version of the forecast package format, the `schema` field of a manifest.
pub const PACKAGE_SCHEMA: u32 = 1;
