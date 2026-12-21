// boundary-no-op: test fixtures run the same SQLx statements with the original bindings and executor.
//! PostgreSQL setup and readback for tests that require the statement to succeed.
//! Bind expressions may have different types. Expand them in SQL placeholder order
//! so SQLx performs the same type checks as a handwritten query.

#[doc(hidden)]
pub use sqlx;

/// Execute a fixture statement and return its query result.
#[macro_export]
macro_rules! execute {
    ($executor:expr, $sql:expr $(, $binding:expr)* $(,)?) => {
        $crate::sqlx::query($sql)
            $(.bind($binding))*
            .execute($executor)
            .await
            .unwrap()
    };
}

/// Read the first column of one row. An explicit output type can precede a semicolon.
#[macro_export]
macro_rules! scalar {
    ($output:ty; $executor:expr, $sql:expr $(, $binding:expr)* $(,)?) => {
        $crate::sqlx::query_scalar::<_, $output>($sql)
            $(.bind($binding))*
            .fetch_one($executor)
            .await
            .unwrap()
    };
    ($executor:expr, $sql:expr $(, $binding:expr)* $(,)?) => {
        $crate::scalar!(_; $executor, $sql $(, $binding)*)
    };
}
