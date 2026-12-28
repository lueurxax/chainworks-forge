pub mod failed_serve;
pub mod host_interruption_sources;
pub mod log_redaction;
pub mod log_retention;
pub mod packaging;
pub mod review_storage;
pub mod steward_runtime;
pub mod storage_startup;
pub mod supervisor;
pub mod xcode_admin;
pub mod xcode_authority_recovery;
pub mod xcode_broker_http;
pub mod xcode_shim_socket;

// P042: the lifecycle reporter lives in `engine` so graphql-server can
// share it. Re-export for callers that were already importing from daemon.
pub use engine::lifecycle_reporter;

#[cfg(test)]
#[path = "../../domain/test-support/records.rs"]
mod test_records;

// boundary-no-op: waveag-ag2 test-only test_postgres centralization; APIs and boundaries unchanged
#[cfg(test)]
use db::test_postgres as pg_fixture;
