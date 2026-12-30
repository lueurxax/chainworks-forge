// Raised from 128 to 256 for the large serde_json::json! macro in tools/reports.rs MCP output assembly.
#![recursion_limit = "256"]

pub mod hot_read_guard;
pub mod http;
pub mod human_files;
pub mod protocol;
pub mod request_context;
pub mod server;
pub mod tools;

#[cfg(test)]
#[path = "../../domain/test-support/records.rs"]
mod test_records;

#[cfg(test)]
#[path = "../../../test-support/northbound/mod.rs"]
mod test_fixtures;

// boundary-no-op: waveag-ag2 test-only test_postgres centralization; APIs and boundaries unchanged
#[cfg(test)]
use db::test_postgres as pg_fixture;
