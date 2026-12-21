//! Exact broker inputs are bound to the live scope and its trusted graph.
//! Fetching bytes does not replace the final admission and socket handoff.
use super::{OutputError, ScopeRecord, ScopeStorage};
use crate::repos::{
    p114_rollout::catalog::{self, AcceptedCatalog},
    workflow_outputs::{self, OutputVersion},
};
use anyhow::{ensure, Context, Result};
use domain::review_context::SourceReference;

/// A policy or liveness check failed after a read began. The broker must
/// close the stream without sending any response, even an error frame.
#[derive(Debug, thiserror::Error)]
#[error("scoped_input_release_denied")]
pub struct InputReleaseDenied;

pub struct ScopedInput<'a> {
    scope: &'a ScopeRecord,
    source: &'a SourceReference,
    roots: &'a [SourceReference],
}

impl ScopeRecord {
    pub async fn prepare_input<'a>(
        &'a self,
        source: &'a SourceReference,
        roots: &'a [SourceReference],
    ) -> Result<ScopedInput<'a>> {
        source.validate()?;
        ensure!(
            self.active().facts().visible_inputs.get(&source.name) == Some(source)
                && roots.contains(source),
            OutputError::Scope
        );
        self.preauthorize_sources(roots).await?;
        Ok(ScopedInput { scope: self, source, roots })
    }
}

impl ScopedInput<'_> {
    pub fn source(&self) -> &SourceReference {
        self.source
    }

    pub async fn catalog(&self, through: i64) -> Result<Option<AcceptedCatalog>> {
        ensure!(through >= self.source.producing_generation, OutputError::Scope);
        let run = self.source.run_id;
        let catalog=catalog::accepted_for_owner(&self.scope.storage.0,run,through).await?;
        self.scope
            .with_handoff(self.roots, || Ok(catalog))
            .await
            .context(InputReleaseDenied)
    }

    pub async fn metadata(&self) -> Result<OutputVersion> {
        self.version(false).await
    }

    pub async fn contents(&self) -> Result<OutputVersion> {
        self.version(true).await
    }

    async fn version(&self, body: bool) -> Result<OutputVersion> {
        let source = self.source;
        let version=workflow_outputs::exact_version(&self.scope.storage.0,source,body).await?;
        ensure!(
            version.run_id == source.run_id
                && version.generation == source.producing_generation
                && version.name == source.name
                && version.sha256 == source.source_sha256,
            OutputError::Corrupt
        );
        self.scope
            .with_handoff(self.roots, || Ok(version))
            .await
            .context(InputReleaseDenied)
    }
}
