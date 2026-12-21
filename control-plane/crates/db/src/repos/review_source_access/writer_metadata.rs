//! Raw metadata retained only by one freshly borrowed queued authorization.
use super::{validate_recipient, Recipient};
use anyhow::Result;
use domain::ids::RunId;
use sqlx::PgConnection;
use std::{
    collections::{HashMap, HashSet},
    mem::size_of,
    sync::Arc,
};

const MAX_ENTRIES: usize = 256;
const MAX_BYTES: usize = 256 * 1024;
// Account the stored value/key and conservative per-entry table bookkeeping.
// Table capacity is additionally bounded by the combined entry limit.
const ENTRY_OVERHEAD: usize = 8 * size_of::<usize>();

pub(super) type Input = (String, Option<i64>, Option<String>, String);
type InputKey = (RunId, i64, String);
type ProducerKey = (RunId, String, String);
type RecipientKey = (RunId, String, String, String);

pub(super) struct ProducerSnapshot {
    pub count: i64,
    pub bytes: i64,
    pub frontier: i64,
    pub malformed: bool,
    pub rows: Vec<(String, String)>,
}

#[derive(Default)]
pub(super) struct Metadata {
    inputs: HashMap<InputKey, Input>,
    producers: HashMap<ProducerKey, Arc<ProducerSnapshot>>,
    recipients: HashSet<RecipientKey>,
    bytes: usize,
}

impl Metadata {
    fn admit(&mut self, bytes: usize) -> bool {
        if self.inputs.len() + self.producers.len() + self.recipients.len() >= MAX_ENTRIES
            || self.bytes.saturating_add(bytes) > MAX_BYTES
        {
            return false;
        }
        self.bytes += bytes;
        true
    }
}

enum Kind<'a> {
    Direct(&'a mut PgConnection),
    Queued {
        tx: &'a mut crate::writer::QueuedTransaction,
        metadata: Metadata,
        input_batch: bool,
    },
}

pub(super) struct Reader<'a>(Kind<'a>);

impl<'a> Reader<'a> {
    pub(super) fn direct(connection: &'a mut PgConnection) -> Self {
        Self(Kind::Direct(connection))
    }
    pub(super) fn queued(tx: &'a mut crate::writer::QueuedTransaction) -> Self {
        Self(Kind::Queued {
            tx,
            metadata: Metadata::default(),
            input_batch: true,
        })
    }
    #[cfg(test)]
    pub(super) fn queued_without_input_batch(tx: &'a mut crate::writer::QueuedTransaction) -> Self {
        Self(Kind::Queued {
            tx,
            metadata: Metadata::default(),
            input_batch: false,
        })
    }
    pub(super) async fn prefetch_inputs(
        &mut self,
        run: RunId,
        generation: i64,
        first: &str,
        remaining: &[String],
    ) {
        if let Kind::Queued {tx,metadata,input_batch:true}=&mut self.0 {
            metadata.prefetch(tx,None,run,generation,first,remaining).await;
        }
    }
    pub(super) fn connection(&mut self) -> &mut PgConnection {
        match &mut self.0 {
            Kind::Direct(connection) => connection,
            Kind::Queued { tx, .. } => tx,
        }
    }
    fn metadata(&self) -> Option<&Metadata> {
        match &self.0 {
            Kind::Direct(_) => None,
            Kind::Queued { metadata, .. } => Some(metadata),
        }
    }
    fn metadata_mut(&mut self) -> Option<&mut Metadata> {
        match &mut self.0 {
            Kind::Direct(_) => None,
            Kind::Queued { metadata, .. } => Some(metadata),
        }
    }
    pub(super) async fn input(
        &mut self,
        run: RunId,
        generation: i64,
        name: &str,
    ) -> Result<Option<Input>> {
        if let Some(value) = self.metadata().and_then(|m|m.get_input(run,generation,name)) {
            return Ok(Some(value));
        }
        let value: Option<Input> = sqlx::query_as("SELECT kind,source_generation,source_sha256,basis_json FROM workflow_output_input_provenance WHERE run_id=$1 AND generation=$2 AND name=$3")
            .bind(run.to_string()).bind(generation).bind(name).fetch_optional(self.connection()).await?;
        // Absence and SQL errors are never retained. A present absence-kind
        // row remains raw metadata whose meaning is checked on every edge.
        if let (Some(value),Some(metadata))=(&value,self.metadata_mut()) {
            metadata.keep_input(run,generation,name,value);
        }
        Ok(value)
    }
    pub(super) fn producer(
        &self,
        run: RunId,
        stage: &str,
        producer: &str,
    ) -> Option<Arc<ProducerSnapshot>> {
        if stage.len().saturating_add(producer.len()) > MAX_BYTES {
            return None;
        }
        self.metadata()?
            .producers
            .get(&(run, stage.to_owned(), producer.to_owned()))
            .cloned()
    }
    pub(super) fn remember_producer(
        &mut self,
        run: RunId,
        stage: &str,
        producer: &str,
        snapshot: ProducerSnapshot,
    ) {
        let Some(metadata) = self.metadata_mut() else {
            return;
        };
        if snapshot.count == 0
            || snapshot.malformed
            || stage.len().saturating_add(producer.len()) > MAX_BYTES
        {
            return;
        }
        let key = (run, stage.to_owned(), producer.to_owned());
        if metadata.producers.contains_key(&key) {
            return;
        }
        let bytes = size_of::<(ProducerKey, Arc<ProducerSnapshot>)>()
            + size_of::<ProducerSnapshot>()
            + ENTRY_OVERHEAD
            + 2 * size_of::<usize>()
            + key.1.capacity()
            + key.2.capacity()
            + snapshot.rows.capacity() * size_of::<(String, String)>()
            + snapshot
                .rows
                .iter()
                .map(|(recipient, body)| recipient.capacity() + body.capacity())
                .sum::<usize>();
        if metadata.admit(bytes) {
            metadata.producers.insert(key, Arc::new(snapshot));
        }
    }
    pub(super) async fn validate_producer(&mut self, recipient: &Recipient) -> Result<()> {
        if self.metadata().is_none() {
            return validate_recipient(self.connection(), recipient).await;
        }
        let key = match recipient {
            Recipient::Agent {
                run_id,
                stage_execution_id,
                role_id,
                agent_execution_id,
            } if stage_execution_id
                .len()
                .saturating_add(role_id.len())
                .saturating_add(agent_execution_id.len())
                <= MAX_BYTES =>
            {
                Some((
                    *run_id,
                    stage_execution_id.clone(),
                    role_id.clone(),
                    agent_execution_id.clone(),
                ))
            }
            _ => None,
        };
        if key
            .as_ref()
            .is_some_and(|key| self.metadata().is_some_and(|m| m.recipients.contains(key)))
        {
            return Ok(());
        }
        validate_recipient(self.connection(), recipient).await?;
        if let (Some(key), Some(metadata)) = (key, self.metadata_mut()) {
            let bytes = size_of::<RecipientKey>()
                + ENTRY_OVERHEAD
                + key.1.capacity()
                + key.2.capacity()
                + key.3.capacity();
            if metadata.admit(bytes) {
                metadata.recipients.insert(key);
            }
        }
        Ok(())
    }
}

impl Metadata {
    // One authorization, one transaction and one namespace. The native
    // release reader carries the store explicitly. Command transactions
    // use their admitted session setting. Neither stores decisions.
    pub(super) async fn prefetch(&mut self,conn:&mut PgConnection,store:Option<&str>,
        run:RunId,generation:i64,first:&str,remaining:&[String]) {
        let metadata=self;
        let entries = metadata.inputs.len() + metadata.producers.len() + metadata.recipients.len();
        let available_entries = MAX_ENTRIES.saturating_sub(entries);
        let available_bytes = MAX_BYTES.saturating_sub(metadata.bytes);
        let mut names = Vec::new();
        let mut seen = HashSet::new();
        let mut name_bytes = 0usize;
        for name in std::iter::once(first).chain(remaining.iter().map(String::as_str)) {
            // Avoid alternative key representations and speculative large keys.
            if name.contains('\0') || name.len() > MAX_BYTES {
                return;
            }
            if metadata
                .inputs
                .keys()
                .any(|key| key.0 == run && key.1 == generation && key.2 == name)
                || !seen.insert(name)
            {
                continue;
            }
            if names.len() >= available_entries || names.len() >= 1024 {
                return;
            }
            name_bytes = name_bytes.saturating_add(name.len());
            names.push(name);
        }
        if names.len() < 2 {
            return;
        }
        // Exact BINARY-bound keys have the requested bytes. Reserve both their
        // retained owned keys and bounded speculative row/key containers.
        let fixed = size_of::<(InputKey, Input)>() + ENTRY_OVERHEAD + 2 * size_of::<String>();
        let reserved = fixed
            .saturating_mul(names.len())
            .saturating_add(name_bytes.saturating_mul(2));
        let Some(payload) = available_bytes
            .checked_sub(reserved)
            .map(|bytes| bytes / names.len())
            .filter(|bytes| *bytes > 0)
        else {
            return;
        };
        // source_generation is a nullable bigint in PostgreSQL. A single
        // typed array retains the key set and keeps the query size constant.
        // A prefetch miss cannot grant access. Each edge still goes through
        // the same source, policy, generation and digest checks.
        let rows = sqlx::query(
            "SELECT name,kind,source_generation,source_sha256,basis_json
               FROM public.workflow_output_input_provenance
              WHERE store_id=coalesce($5,current_setting('chainworks.store_id')) AND run_id=$1 AND generation=$2 AND name=ANY($3::text[])
                AND octet_length(kind)::bigint+coalesce(octet_length(source_sha256),0)
                    +octet_length(basis_json)<=$4",
        ).bind(run.to_string()).bind(generation).bind(&names).bind(payload as i64)
         .bind(store).fetch_all(conn).await;
        let Ok(rows) = rows else { return };
        use sqlx::Row;
        let mut decoded = Vec::new();
        for row in rows {
            let raw = (|| -> Result<(String, Input), sqlx::Error> {
                Ok((
                    row.try_get(0)?,
                    (
                        row.try_get(1)?,
                        row.try_get(2)?,
                        row.try_get(3)?,
                        row.try_get(4)?,
                    ),
                ))
            })();
            let Ok((name, value)) = raw else {
                return;
            };
            if !names.contains(&name.as_str()) {
                return;
            }
            decoded.push((name, value));
        }

        for (name, value) in decoded {
            // Syntax screening only declines speculative retention. Meaning,
            // policy, generation and hashes are still checked at each edge.
            if serde_json::from_str::<serde_json::Value>(&value.3).is_err() {
                continue;
            }
            let key = (run, generation, name);
            if metadata.inputs.contains_key(&key) {
                continue;
            }
            let bytes = size_of::<(InputKey, Input)>()
                + ENTRY_OVERHEAD
                + key.2.capacity()
                + value.0.capacity()
                + value.2.as_ref().map_or(0, String::capacity)
                + value.3.capacity();
            if metadata.admit(bytes) {
                metadata.inputs.insert(key, value);
            }
        }
    }

    pub(super) fn get_input(&self,run:RunId,generation:i64,name:&str) -> Option<Input> {
        if name.len()>MAX_BYTES {return None;}
        self.inputs.get(&(run,generation,name.to_owned())).cloned()
    }
    pub(super) fn keep_input(&mut self,run:RunId,generation:i64,name:&str,value:&Input) {
        if name.len()>MAX_BYTES {return;}
        let key=(run,generation,name.to_owned());
        let bytes=size_of::<(InputKey, Input)>()+ENTRY_OVERHEAD+key.2.capacity()
            +value.0.capacity()+value.2.as_ref().map_or(0,String::capacity)+value.3.capacity();
        if self.admit(bytes) { self.inputs.insert(key,value.clone()); }
    }
}
