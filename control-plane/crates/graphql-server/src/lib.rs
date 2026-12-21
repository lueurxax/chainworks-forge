mod human_files;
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

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
