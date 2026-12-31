pub mod evidence_spool;
pub mod hot_read_guard;
pub mod lock_file;
pub mod metrics;
pub mod p046_retry;
pub mod pool;
pub mod repos;
pub mod review_storage;
pub mod session_store;
pub mod work_item;
pub mod write_class;
pub mod writer;

pub use repos::artifact_contracts;

#[cfg(test)]
pub(crate) mod test_harness;

#[cfg(test)]
#[path = "../../domain/test-support/records.rs"]
mod test_records;

mod review_context_fingerprint;

#[cfg(any(test, feature = "test-support"))]
pub mod test_postgres;
#[cfg(test)]
pub(crate) use test_postgres as pg_fixture;
