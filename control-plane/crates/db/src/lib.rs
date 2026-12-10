pub mod bypass_allowlist;
pub mod evidence_spool;
pub mod hot_read_guard;
pub mod metrics;
pub mod migrate;
pub mod operation_registry;
pub mod p046_retry;
pub mod pool;
pub mod repos;
pub mod review_storage;
pub mod work_item;
pub mod write_class;
pub mod writer;

pub use repos::artifact_contracts;

#[cfg(test)]
#[path = "../../domain/test-support/records.rs"]
mod test_records;

#[cfg(test)]
extern crate self as db;
#[cfg(test)]
#[path = "../tests/fixtures/registered_pool.rs"]
mod pool_fixture;

mod review_context_fingerprint;
