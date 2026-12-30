//! Logic shared by the `valley` server and the `edge` node.
//!
//! Native decoders and geospatial libraries must not be linked here:
//! they belong to the `valley` crate only.

pub mod config;
pub mod domain;

/// Version of the forecast package format, the `schema` field of a manifest.
pub const PACKAGE_SCHEMA: u32 = 1;
