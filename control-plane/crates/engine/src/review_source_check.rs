//! A review source access check either answers or it does not. Only an answer
//! may be recorded as a denial. A check PostgreSQL left unanswered still
//! withholds the prompt, but it leaves no observation behind.
// boundary-no-op: agent dispatch only; GraphQL/MCP callers, capabilities and denial codes are unchanged.
use anyhow::Error;
use db::{repos::review_source_access, review_storage::StorageError};

/// The text is the same for every recipient and source.
#[derive(Debug, thiserror::Error)]
#[error("input_context_review_source_check_unavailable")]
pub(crate) struct SourceCheckUnavailable;

impl SourceCheckUnavailable {
    pub(crate) fn error() -> Error {
        Error::new(StorageError::Unavailable).context(Self)
    }
}

/// `None` keeps the caller on its denial path, including for errors nobody
/// recognized. The driver error stops here: it can carry query text.
pub(crate) fn undecided(error: &Error) -> Option<Error> {
    let reason = review_source_access::unfinished_check(error)?;
    tracing::warn!(reason, "review source access check ended without a decision");
    Some(SourceCheckUnavailable::error())
}
