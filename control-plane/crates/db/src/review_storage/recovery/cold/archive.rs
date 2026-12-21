//! Independent, linked full logical images. The head and the live execution
//! witness are separate inputs on restart. A directory cannot confer authority
//! to serve its contents merely by carrying a matching head file.
use super::super::proof_files::records::{sha256_hex, Locked};
use super::{objects, sessions, Bundle, Owner, BACKUP_WINDOW_MS};
use crate::review_storage::backend::BackupSession;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RecoveryWitness {
    execution_sha256: String,
}

impl RecoveryWitness {
    pub(crate) fn from_image(image: &sessions::Snapshot) -> Result<Self> {
        Ok(Self {
            execution_sha256: sha256_hex(&serde_json::to_vec(image)?),
        })
    }
}

/// Retain the successful receipt independently of the files it names.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Seal {
    position: u64,
    sha256: String,
    length: u64,
}

impl Seal {
    pub fn sha256(&self) -> &str {
        &self.sha256
    }
    pub fn position(&self) -> u64 {
        self.position
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    previous: Option<Seal>,
    image: Bundle,
}

/// A live worker can reuse the decoded metadata of a previously verified
/// ancestor only after reading and hashing the entire sealed file again.
/// No bytes, policy decisions, or file verification results are retained.
/// The cache belongs to one worker and never crosses a restart or restore.
#[derive(Default)]
pub(super) struct History(std::collections::BTreeMap<u64, Ancestor>);

struct Ancestor {
    owner: Owner,
    seal: Seal,
    previous: Option<Seal>,
    frontier: (i64, serde_json::Value),
    inventory: objects::Inventory,
}

impl History {
    fn remember(&mut self, entry: Ancestor) {
        // Keep the most recent records. Falling out of the window only
        // changes the amount of decoding on the next verification.
        if entry.inventory.len() <= 2048 {
            self.0.insert(entry.seal.position, entry);
            if self.0.len() > 32 {
                self.0.pop_first();
            }
        }
    }
}

pub struct Archive<'a> {
    path: &'a Path,
    owner: &'a Owner,
    lifecycle: super::super::proof_files::Owner,
    object_pin: super::super::proof_files::Owner,
}

async fn blocking<T: Send + 'static>(
    folder: &Arc<Locked>,
    op: impl FnOnce(&Locked) -> Result<T> + Send + 'static,
) -> Result<T> {
    let dir = folder.clone();
    tokio::task::spawn_blocking(move || op(&dir)).await?
}

impl<'a> Archive<'a> {
    pub fn new(path: &'a Path, owner: &'a Owner) -> Result<Self> {
        ensure!(path.is_absolute(), "invalid_archive_root");
        Ok(Self { path, owner, lifecycle: None, object_pin: None })
    }

    pub(in crate::review_storage::recovery) fn with_lifecycle(mut self, lock: Arc<std::fs::File>) -> Self {
        self.lifecycle = Some(lock);
        self
    }

    pub(in crate::review_storage::recovery) fn with_object_pin(mut self, pin: std::fs::File) -> Self {
        self.object_pin = Some(Arc::new(pin));
        self
    }

    pub(super) async fn lock(&self, create: bool, expected: Option<&Seal>) -> Result<Arc<Locked>> {
        let path = self.path.to_owned();
        let lifecycle = self.lifecycle.clone();
        let object_pin = self.object_pin.clone();
        let wanted = expected.map(serde_json::to_vec).transpose()?;
        tokio::task::spawn_blocking(move || {
            let mut folder = Locked::open(&path, create)?;
            folder.lifecycle = lifecycle;
            folder.object_pin = object_pin;
            ensure!(folder.head()? == wanted, "archive_head_changed");
            Ok(Arc::new(folder))
        })
        .await?
    }

    async fn record(&self, folder: &Arc<Locked>, seal: &Seal) -> Result<(Record, objects::Inventory)> {
        let seal = seal.clone();
        let owner = self.owner.clone();
        let (record, inventory) = blocking(folder, move |dir| {
            let raw = dir.read(&seal.sha256, seal.length)?;
            let record = serde_json::from_slice::<Record>(&raw)?;
            ensure!(
                seal.position > 0
                    && record.previous.as_ref().map_or(0, |p| p.position) == seal.position - 1,
                "archive_link_missing"
            );
            record.image.validate(&owner)?;
            let inventory = objects::Inventory::from_image(&record.image.execution)?;
            Ok((record, inventory))
        })
        .await?;
        inventory.verify(&self.path.join("workflow-objects")).await?;
        Ok((record, inventory))
    }

    fn frontier(bundle: &Bundle) -> Result<(i64, serde_json::Value)> {
        let row = &bundle.execution.tables["execution_frontiers"][0];
        let seq = row["applied_seq"]
            .as_i64()
            .context("missing_execution_frontier")?;
        Ok((seq, row["token"].clone()))
    }

    fn follows(older: (i64, serde_json::Value), newer: (i64, serde_json::Value)) -> Result<()> {
        ensure!(
            older.0 < newer.0 || older == newer,
            "archive_frontier_regressed"
        );
        Ok(())
    }

    // Every record is independently complete, including the bytes required by
    // earlier points. Never silently skip a broken predecessor to use a newer one.
    pub(super) async fn verified(&self, folder: &Arc<Locked>, last: &Seal) -> Result<Bundle> {
        self.verify_chain(folder, last, None).await
    }

    async fn verify_chain(
        &self,
        folder: &Arc<Locked>,
        last: &Seal,
        history: Option<&mut History>,
    ) -> Result<Bundle> {
        self.verify_chain_until(folder, last, history, || false).await
    }

    async fn verify_chain_until(
        &self,
        folder: &Arc<Locked>,
        last: &Seal,
        mut history: Option<&mut History>,
        mut stopping: impl FnMut() -> bool,
    ) -> Result<Bundle> {
        let mut next = Some(last.clone());
        let mut tip = None;
        let mut high = None;
        while let Some(seal) = next {
            // Complete each in-flight verification under the original lock.
            // Only unpublished periodic staging can yield between ancestors.
            if stopping() {
                return Err(super::continuous::StagingStopped.into());
            }
            // Always decode the tip. On a hit, Locked::verify repeats ownership,
            // size, no-follow, link count and digest checks. Every referenced
            // object and proof must still verify under this archive root.
            let known = history.as_deref().and_then(|h| h.0.get(&seal.position))
                .filter(|a| tip.is_some() && &a.owner == self.owner && a.seal == seal);
            let current = if let Some(ancestor) = known {
                let key = seal.clone();
                blocking(folder, move |dir| dir.verify(&key.sha256, key.length)).await?;
                ancestor.inventory.verify(&self.path.join("workflow-objects")).await?;
                next = ancestor.previous.clone();
                ancestor.frontier.clone()
            } else {
                let (record, inventory) = self.record(folder, &seal).await?;
                let frontier = Self::frontier(&record.image)?;
                next = record.previous;
                if let Some(h) = history.as_deref_mut() {
                    h.remember(Ancestor {
                        owner: self.owner.clone(),
                        seal,
                        previous: next.clone(),
                        frontier: frontier.clone(),
                        inventory,
                    });
                }
                if tip.is_none() {
                    tip = Some(record.image);
                }
                frontier
            };
            if let Some(newer) = high.replace(current.clone()) {
                Self::follows(current, newer)?;
            }
        }
        folder.check()?;
        tip.context("archive_link_missing")
    }

    /// The caller supplies the last acknowledged seal, or None for a new
    /// archive only. Failed capture or rehearsal leaves the old head in place.
    pub async fn seal(
        &self,
        session: &BackupSession,
        objects: &Path,
        previous: Option<&Seal>,
    ) -> Result<Seal> {
        Ok(self.seal_with_witness(session, objects, previous).await?.0)
    }

    pub(crate) async fn seal_with_witness(
        &self,
        session: &BackupSession,
        objects: &Path,
        previous: Option<&Seal>,
    ) -> Result<(Seal, RecoveryWitness)> {
        self.append_verified(session, objects, previous, None, None).await
    }

    pub(super) async fn append_verified(
        &self,
        session: &BackupSession,
        objects: &Path,
        previous: Option<&Seal>,
        journal: Option<&super::continuous::Journal<'_>>,
        history: Option<&mut History>,
    ) -> Result<(Seal, RecoveryWitness)> {
        ensure!(
            objects.is_absolute()
                && !objects.starts_with(self.path)
                && !self.path.starts_with(objects),
            "invalid_archive_root"
        );
        let folder = self.lock(previous.is_none(), previous).await?;
        // Keep the exclusive directory lock throughout. Older records are
        // immutable. A continuous point holds its snapshot and GC pin to publication.
        let history_start = tokio::time::Instant::now();
        let prior_image = match previous {
            Some(last) => {
                let stopping = || journal.is_some_and(super::continuous::Journal::stopping);
                let prior = self.verify_chain_until(&folder, last, history, stopping).await?;
                if stopping() {
                    return Err(super::continuous::StagingStopped.into());
                }
                let (frontier, digest, witness) = blocking(&folder, move |_| {
                    Ok((Self::frontier(&prior)?, sha256_hex(&serde_json::to_vec(&prior)?),
                        RecoveryWitness::from_image(&prior.execution)?))
                }).await?;
                if let Some(j) = journal {
                    let receipt = j.previous.as_ref().context("archive_receipt_changed")?;
                    ensure!(
                        &receipt.seal == last
                            && receipt.current == witness,
                        "cold_authority_reconciliation_required"
                    );
                }
                Some((frontier, digest))
            }
            None => None,
        };
        let history_ms = history_start.elapsed().as_millis() as u64;
        if journal.is_some_and(super::continuous::Journal::stopping) {
            return Err(super::continuous::StagingStopped.into());
        }
        let started = match journal {
            Some(j) => j.capture_time().await?,
            None => 0,
        };
        let position = previous
            .map_or(0, |p| p.position)
            .checked_add(1)
            .context("archive_position_overflow")?;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(BACKUP_WINDOW_MS as u64);
        let (seal, witness, pin) = tokio::time::timeout_at(deadline, async {
            let (mut bundle, mut pin) =
                super::capture_pinned(session, self.owner, objects, self.path, Some(&folder), journal).await?;
            // Staging has not written a record or advanced the journal.
            if journal.is_some_and(super::continuous::Journal::stopping) {
                pin.release().await?;
                return Err(super::continuous::StagingStopped.into());
            }
            // A quiet server needs a new proof of freshness, not another
            // complete copy. Compare the entire canonical image, including
            // payloads, and rehearse it under the same snapshot pin.
            if let (Some(_), Some(last), Some((_, digest))) = (journal, previous, &prior_image) {
                let (captured, hash) = blocking(&folder, move |_| {
                    let hash = sha256_hex(&serde_json::to_vec(&bundle)?);
                    Ok((bundle, hash))
                }).await?;
                bundle = captured;
                if journal.is_some_and(super::continuous::Journal::stopping) {
                    pin.release().await?;
                    return Err(super::continuous::StagingStopped.into());
                }
                if hash == *digest {
                    sessions::verify_temporary(&session.pool, &bundle.execution).await?;
                    pin.confirm().await?;
                    let witness = RecoveryWitness::from_image(&bundle.execution)?;
                    return Ok((last.clone(), witness, pin));
                }
            }
            // From the first append through prepare, rename and promotion,
            // always drain publication, including readback and rehearsal.
            let prior = previous.cloned();
            let seal = blocking(&folder, move |dir| {
                let bytes = serde_json::to_vec(&Record {
                    previous: prior,
                    image: bundle,
                })?;
                Ok(Seal {
                    position,
                    sha256: dir.append(&bytes)?,
                    length: bytes.len() as u64,
                })
            })
            .await?;
            let (record, _) = self.record(&folder, &seal).await?;
            ensure!(record.previous.as_ref() == previous, "archive_link_missing");
            let recorded = record.image;
            if let Some((old, _)) = prior_image {
                Self::follows(old, Self::frontier(&recorded)?)?;
            }
            sessions::verify_temporary(&session.pool, &recorded.execution).await?;
            pin.confirm().await?;
            Ok::<_, anyhow::Error>((seal, RecoveryWitness::from_image(&recorded.execution)?, pin))
        })
        .await
        .context("backup_window_expired")??;
        tracing::info!(
            history_ms,
            checked_ms = history_start.elapsed().as_millis() as u64,
            position = seal.position,
            "execution archive chain and pinned image checked"
        );
        if let Some(journal) = journal {
            if Some(&seal) == previous {
                folder.check()?;
                ensure!(
                    folder.head()? == Some(serde_json::to_vec(&seal)?),
                    "archive_head_changed"
                );
                tokio::time::timeout_at(deadline, journal.refresh(&seal, &witness, started))
                    .await
                    .context("backup_window_expired")??;
                pin.release().await?;
                return Ok((seal, witness));
            }
            tokio::time::timeout_at(deadline, journal.prepare(&seal, &witness, started))
                .await
                .context("backup_window_expired")??;
        }
        let before = previous.map(serde_json::to_vec).transpose()?;
        let after = serde_json::to_vec(&seal)?;
        // A cancelled async caller cannot release the snapshot or object pin while
        // the blocking rename is still in flight. The thread owns both pins.
        let pin = blocking(&folder, move |dir| {
            dir.publish(before.as_deref(), &after, deadline.into_std())?;
            Ok(pin)
        })
        .await?;
        pin.release().await?;
        if let Some(journal) = journal {
            journal.promote(&seal, &witness).await?;
        }
        Ok((seal, witness))
    }

    pub(in crate::review_storage::recovery) async fn repair_source(
        &self,
        last: &Seal,
        current: &RecoveryWitness,
        objects: &Path,
    ) -> Result<(sessions::Snapshot, Vec<super::CapturedCandidate>)> {
        ensure!(
            objects.is_absolute()
                && !objects.starts_with(self.path)
                && !self.path.starts_with(objects),
            "invalid_restore_destination"
        );
        let folder = self.lock(false, Some(last)).await?;
        let image = self.verified(&folder, last).await?;
        ensure!(
            &RecoveryWitness::from_image(&image.execution)? == current,
            "cold_authority_reconciliation_required"
        );
        super::objects::copy(
            &image.execution,
            &self.path.join("workflow-objects"),
            objects,
        )
        .await?;
        Ok((image.execution, image.candidates))
    }

    /// Reconcile the entire current authority before any installation. The
    /// witness must come from trusted live state outside the recovery folder.
    pub async fn recover(
        &self,
        pg: &PgPool,
        objects: &Path,
        last: &Seal,
        current: &RecoveryWitness,
    ) -> Result<()> {
        ensure!(
            objects.is_absolute()
                && !objects.starts_with(self.path)
                && !self.path.starts_with(objects),
            "invalid_restore_destination"
        );
        let folder = self.lock(false, Some(last)).await?;
        let image = self.verified(&folder, last).await?;
        ensure!(
            &RecoveryWitness::from_image(&image.execution)? == current,
            "cold_authority_reconciliation_required"
        );
        super::restore_verified(pg, self.owner, image, self.path, objects).await
    }
}

#[cfg(test)]
impl Archive<'_> {
    /// Exercise the exact continuous worker path against a warm predecessor.
    pub(crate) async fn check_live_history(&self, last: &Seal, previous: &Seal) -> Result<()> {
        let folder = self.lock(false, Some(last)).await?;
        let mut history = History::default();
        self.verify_chain(&folder, last, Some(&mut history)).await?;
        ensure!(history.0.contains_key(&previous.position), "uncached_predecessor");
        self.verify_chain(&folder, last, Some(&mut history)).await?;
        // Stop between the verified tip and its predecessor. The caller must
        // get a typed cancellation, never a successful partial chain or a
        // changed head. A fresh verification still detects tampering below.
        let mut steps = 0;
        let interrupted = self.verify_chain_until(&folder, last, Some(&mut history), || {
            steps += 1;
            steps > 1
        }).await;
        ensure!(steps == 2 && interrupted.err().is_some_and(|e|
            e.is::<super::continuous::StagingStopped>()), "partial_archive_chain_accepted");
        ensure!(folder.head()? == Some(serde_json::to_vec(last)?), "archive_head_changed");
        let path = self.path.join(previous.sha256());
        let bytes = tokio::fs::read(&path).await?;
        let mut damaged = bytes.clone();
        damaged[0] ^= 1;
        tokio::fs::write(&path, damaged).await?;
        let invalid = self.verify_chain(&folder, last, Some(&mut history)).await;
        tokio::fs::write(&path, bytes).await?;
        ensure!(invalid.err().is_some_and(|e| e.to_string() == "archive_hash"),
                "corrupt_predecessor_accepted");
        self.verify_chain(&folder, last, Some(&mut history)).await?;
        Ok(())
    }
}
