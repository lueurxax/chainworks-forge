//! Offline SQL for an installation owned by the migration role.
//! Supplying a connection or reading the runtime profile is unnecessary.
fn main() {
    print!("{}", db::session_store::execution_schema_sql());
}
