mod human_files;
mod run_diagnostic;
pub mod auth_layer;
pub mod request_id;
pub mod review_context;
pub mod schema;
pub mod server;
pub mod types;

#[cfg(test)]
#[path = "../../domain/test-support/records.rs"]
mod test_records;

#[cfg(test)]
#[path = "../../../test-support/northbound/mod.rs"]
mod test_fixtures;

// boundary-no-op: waveag-ag2 test-only test_postgres centralization; APIs and boundaries unchanged
#[cfg(test)]
use db::test_postgres as pg_fixture;
