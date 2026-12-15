//! P039 wire contracts, not execution or caller authority.
//!
//! Deserialize raw JSON into these DTOs to retain duplicate-field detection.
//! Deserializing a `serde_json::Value` cannot detect keys its parser discarded.
//! Root ownership, provenance, policy, access and cursor binding require fresh
//! service checks; syntactically valid paths or IDs never establish those facts.

use serde::{de, Deserialize, Deserializer, Serialize};
use std::collections::BTreeSet;
use uuid::Uuid;

use crate::run_carry_forward::ContentDigest;

pub const MAX_REQUEST_BYTES: usize = 1024 * 1024;
pub const MAX_SUMMARY_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid P039 wire value: {0}")]
pub struct WireError(pub &'static str);

/// Apply the transport byte ceiling before deserializing (not after a Value).
pub fn parse_request<T: de::DeserializeOwned>(bytes: &[u8]) -> Result<T, serde_json::Error> {
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(de::Error::custom("P039 request exceeds 1 MiB"));
    }
    serde_json::from_slice(bytes)
}

macro_rules! validated_string_newtype {
    ($(#[$meta:meta])* $name:ident, |$val:ident| $check:expr $(; $($extra:item)*)?) => {
        $(#[$meta])*
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl TryFrom<String> for $name {
            type Error = WireError;
            fn try_from($val: String) -> Result<Self, Self::Error> {
                $check?;
                Ok(Self($val))
            }
        }

        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }
            $($($extra)*)?
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.0
            }
        }
    };
}

macro_rules! validated_copy_newtype {
    ($name:ident($inner:ty, $wire:literal), |$val:ident| $check:expr) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(try_from = $wire, into = $wire)]
        pub struct $name($inner);

        impl TryFrom<$inner> for $name {
            type Error = WireError;
            fn try_from($val: $inner) -> Result<Self, Self::Error> {
                $check?;
                Ok(Self($val))
            }
        }

        impl $name {
            pub fn get(self) -> $inner {
                self.0
            }
        }

        impl From<$name> for $inner {
            fn from(value: $name) -> Self {
                value.0
            }
        }
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CanonicalUuid(Uuid);

impl TryFrom<String> for CanonicalUuid {
    type Error = WireError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        let id = Uuid::parse_str(&value).map_err(|_| WireError("UUID"))?;
        if id.to_string() != value {
            return Err(WireError("canonical lowercase UUID required"));
        }
        Ok(Self(id))
    }
}

impl CanonicalUuid {
    pub fn as_uuid(self) -> Uuid {
        self.0
    }
}

impl From<Uuid> for CanonicalUuid {
    fn from(value: Uuid) -> Self {
        Self(value)
    }
}

impl From<CanonicalUuid> for String {
    fn from(value: CanonicalUuid) -> Self {
        value.0.to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "CanonicalUuid", into = "CanonicalUuid")]
pub struct CallerRequestId(CanonicalUuid);

impl TryFrom<CanonicalUuid> for CallerRequestId {
    type Error = WireError;
    fn try_from(value: CanonicalUuid) -> Result<Self, Self::Error> {
        if value.0.get_version() != Some(uuid::Version::Random)
            || value.0.get_variant() != uuid::Variant::RFC4122
        {
            return Err(WireError("caller_request_id must be UUIDv4"));
        }
        Ok(Self(value))
    }
}

impl CallerRequestId {
    pub fn as_uuid(self) -> Uuid {
        self.0.as_uuid()
    }
}

impl From<CallerRequestId> for CanonicalUuid {
    fn from(value: CallerRequestId) -> Self {
        value.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BoundedText<const N: usize>(String);

impl<const N: usize> TryFrom<String> for BoundedText<N> {
    type Error = WireError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.trim().is_empty() || value.len() > N || value.contains('\0') {
            return Err(WireError("empty, oversized or NUL-containing string"));
        }
        Ok(Self(value))
    }
}

impl<const N: usize> BoundedText<N> {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<const N: usize> From<BoundedText<N>> for String {
    fn from(value: BoundedText<N>) -> Self {
        value.0
    }
}

pub type Reason = BoundedText<4096>;
pub type DefinitionPath = BoundedText<4096>;
pub type PageCursor = BoundedText<4096>;

validated_string_newtype!(
    #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
    RelativePath,
    |value| {
        let path = value.strip_suffix('/').unwrap_or(&value);
        if value.len() > 4096
            || value.chars().any(char::is_control)
            || value.contains(['\\', ':'])
            || path
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
        {
            Err(WireError("normalized relative path required"))
        } else {
            Ok(())
        }
    }
);

validated_copy_newtype!(PageLimit(u16, "u16"), |value| {
    (1..=500)
        .contains(&value)
        .then_some(())
        .ok_or(WireError("limit must be 1..=500"))
});

impl Default for PageLimit {
    fn default() -> Self {
        Self(100)
    }
}

validated_copy_newtype!(OperationVersion(u64, "u64"), |value| {
    (value != 0 && value <= i64::MAX as u64)
        .then_some(())
        .ok_or(WireError("positive i64 version required"))
});

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct BoundedList<T, const N: usize>(Vec<T>);

impl<T, const N: usize> TryFrom<Vec<T>> for BoundedList<T, N> {
    type Error = WireError;
    fn try_from(value: Vec<T>) -> Result<Self, Self::Error> {
        if value.len() > N {
            return Err(WireError("too many entries"));
        }
        Ok(Self(value))
    }
}

impl<T, const N: usize> BoundedList<T, N> {
    pub fn as_slice(&self) -> &[T] {
        &self.0
    }
    pub fn into_vec(self) -> Vec<T> {
        self.0
    }
}

impl<'de, T: Deserialize<'de>, const N: usize> Deserialize<'de> for BoundedList<T, N> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor<T, const N: usize>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>, const N: usize> de::Visitor<'de> for Visitor<T, N> {
            type Value = BoundedList<T, N>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                write!(f, "at most {N} entries")
            }
            fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut values = Vec::new();
                while let Some(value) = seq.next_element()? {
                    if values.len() == N {
                        return Err(de::Error::custom("too many entries"));
                    }
                    values.push(value);
                }
                Ok(BoundedList(values))
            }
        }
        deserializer.deserialize_seq(Visitor::<T, N>(std::marker::PhantomData))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CarryForwardProfile {
    #[serde(rename = "implementation_restart_v1")]
    ImplementationRestartV1,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum InputReference {
    Artifact { id: CanonicalUuid },
    CarriedInput { id: CanonicalUuid },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "bool", into = "bool")]
pub struct IncludeDirtyWork;

impl TryFrom<bool> for IncludeDirtyWork {
    type Error = WireError;
    fn try_from(value: bool) -> Result<Self, Self::Error> {
        if value {
            Ok(Self)
        } else {
            Err(WireError("dirty work cannot be discarded"))
        }
    }
}

impl From<IncludeDirtyWork> for bool {
    fn from(_: IncludeDirtyWork) -> Self {
        true
    }
}

macro_rules! wire_structs {
    ($($(#[$m:meta])* pub struct $name:ident { $($body:tt)* })*) => {
        $(
            $(#[$m])*
            #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
            #[serde(deny_unknown_fields)]
            pub struct $name { $($body)* }
        )*
    };
}

macro_rules! wire_enums {
    ($($(#[$m:meta])* pub enum $name:ident { $($body:tt)* })*) => {
        $(
            $(#[$m])*
            #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
            #[serde(rename_all = "snake_case")]
            pub enum $name { $($body)* }
        )*
    };
}

wire_structs! {
    pub struct ExcludedWorkspacePath {
        pub path: RelativePath,
        pub reason: Reason,
    }
    pub struct CarryForwardSelection {
        pub proposal_input: InputReference,
        #[serde(deserialize_with = "unique_references")]
        pub reference_inputs: BoundedList<InputReference, 128>,
        pub include_dirty_work: IncludeDirtyWork,
        #[serde(deserialize_with = "unique_exclusions")]
        pub excluded_workspace_paths: BoundedList<ExcludedWorkspacePath, 128>,
    }
}

fn unique_bounded<'de, T: Deserialize<'de>, K: Ord, const N: usize, D: Deserializer<'de>>(
    d: D,
    key: impl Fn(&T) -> K,
    msg: &str,
) -> Result<BoundedList<T, N>, D::Error> {
    let values = BoundedList::<T, N>::deserialize(d)?;
    if values.0.iter().map(key).collect::<BTreeSet<_>>().len() != values.0.len() {
        return Err(de::Error::custom(msg));
    }
    Ok(values)
}

fn unique_references<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<BoundedList<InputReference, 128>, D::Error> {
    unique_bounded(d, |e: &InputReference| e.clone(), "duplicate reference")
}

fn unique_exclusions<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<BoundedList<ExcludedWorkspacePath, 128>, D::Error> {
    unique_bounded(
        d,
        |e: &ExcludedWorkspacePath| e.path.as_str().trim_end_matches('/').to_owned(),
        "duplicate exclusion",
    )
}

wire_structs! {
    pub struct CarryForwardDeliveryConfiguration {
        pub repo_identifier: BoundedText<4096>,
        pub repo_root: DefinitionPath,
        pub base_branch: BoundedText<4096>,
        pub worktree_base_path: DefinitionPath,
        pub target_branch: BoundedText<4096>,
        pub release_target_id: Option<BoundedText<4096>>,
        pub release_mode: Option<BoundedText<64>>,
    }
}

validated_string_newtype!(
    /// Strict JSON-string payload matching the existing StartRun delivery shape.
    /// The service must bind its repository and generated destinations to the source.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    DeliveryConfigurationJson,
    |value| {
        if value.len() > MAX_REQUEST_BYTES {
            return Err(WireError("delivery configuration too large"));
        }
        serde_json::from_str::<CarryForwardDeliveryConfiguration>(&value)
            .map(|_| ())
            .map_err(|_| WireError("invalid delivery configuration"))
    };
    pub fn decode(&self) -> CarryForwardDeliveryConfiguration {
        serde_json::from_str(&self.0).expect("validated immutable delivery configuration")
    }
);

wire_structs! {
    pub struct PreviewTarget {
        pub workflow_yaml_path: DefinitionPath,
        pub agent_catalog_yaml_path: DefinitionPath,
        pub expected_workflow_snapshot_hash: Option<ContentDigest>,
        pub expected_catalog_snapshot_hash: Option<ContentDigest>,
        pub delivery_configuration_json: DeliveryConfigurationJson,
    }
    pub struct CarryForwardTarget {
        pub workflow_yaml_path: DefinitionPath,
        pub agent_catalog_yaml_path: DefinitionPath,
        pub expected_workflow_snapshot_hash: ContentDigest,
        pub expected_catalog_snapshot_hash: ContentDigest,
        pub delivery_configuration_json: DeliveryConfigurationJson,
    }
    pub struct ContinuationPreviewRequest {
        pub run_id: CanonicalUuid,
        pub target: PreviewTarget,
        pub selection: CarryForwardSelection,
        pub profile: CarryForwardProfile,
        pub cursor: Option<PageCursor>,
        #[serde(default)]
        pub limit: PageLimit,
    }
    pub struct ContinueBlockedRequest {
        pub run_id: CanonicalUuid,
        pub target: CarryForwardTarget,
        pub selection: CarryForwardSelection,
        pub profile: CarryForwardProfile,
        pub cursor: Option<PageCursor>,
        #[serde(default)]
        pub limit: PageLimit,
        pub expected_plan_sha256: ContentDigest,
        pub caller_request_id: CallerRequestId,
        pub reason: Reason,
    }
    pub struct ContinuationGetRequest {
        pub operation_id: CanonicalUuid,
        pub cursor: Option<PageCursor>,
        #[serde(default)]
        pub limit: PageLimit,
    }
    pub struct ContinuationActivateRequest {
        pub operation_id: CanonicalUuid,
        pub expected_version: OperationVersion,
        pub expected_manifest_sha256: ContentDigest,
        pub caller_request_id: CallerRequestId,
    }
    pub struct ContinuationReconcileRequest {
        pub operation_id: CanonicalUuid,
        pub expected_version: OperationVersion,
        pub caller_request_id: CallerRequestId,
        pub reason: Reason,
    }
    pub struct ContinuationAbortRequest {
        pub operation_id: CanonicalUuid,
        pub expected_version: OperationVersion,
        pub caller_request_id: CallerRequestId,
        pub reason: Reason,
    }
}

macro_rules! wire_literal {
    ($name:ident, $value:literal) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name {
            #[serde(rename = $value)]
            V1,
        }
    };
}

wire_literal!(CommandResultSchema, "run_continuation_command_result_v1");
wire_literal!(ReadbackSchema, "run_continuation_readback_v1");
wire_literal!(AdmissionSchema, "run_continuation_admission_v1");
wire_literal!(LinksSchema, "run_carry_forward_links_v1");
wire_literal!(PreviewPageSchema, "run_carry_forward_preview_page_v1");
wire_literal!(PreviewHoldSchema, "run_carry_forward_preview_hold_v1");
wire_literal!(PreviewStaleSchema, "run_carry_forward_preview_stale_v1");
wire_literal!(PreviewStaleCode, "preview_stale");
wire_literal!(RefreshPreviewAction, "refresh_preview");
wire_literal!(TransportErrorSchema, "p039_transport_error_v1");
wire_literal!(CommandOutcomeUnknownCode, "command_outcome_unknown");
wire_literal!(ReplaySameRequestAction, "replay_same_request");

crate::enum_text::impl_text_codec! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ContinuationPhase {
        Preparing => "preparing",
        Prepared => "prepared",
        Aborting => "aborting",
        NeedsReconciliation => "needs_reconciliation",
        Activated => "activated",
        Aborted => "aborted",
    }
    as_str(self);
    parse_error("unknown ContinuationPhase: ");
}

/// Unknown phases are retained only for diagnostics, never for commands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "BoundedText<256>", into = "BoundedText<256>")]
pub struct ReadbackPhase(BoundedText<256>);

impl ReadbackPhase {
    pub fn known(&self) -> Option<ContinuationPhase> {
        self.0.as_str().parse().ok()
    }
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl From<BoundedText<256>> for ReadbackPhase {
    fn from(value: BoundedText<256>) -> Self {
        Self(value)
    }
}

impl From<ReadbackPhase> for BoundedText<256> {
    fn from(value: ReadbackPhase) -> Self {
        value.0
    }
}

impl From<ContinuationPhase> for ReadbackPhase {
    fn from(value: ContinuationPhase) -> Self {
        Self(BoundedText(value.as_str().into()))
    }
}

wire_enums! {
    pub enum ContinuationReasonCode {
        SourceNotBlocked, SourceBusy, SourceContinued, ContinuationInProgress, UnsupportedFrontier,
        TargetProfileInvalid, TargetPolicyIncompatible, SourceChanged, PreparedMaterialChanged,
        ArtifactProvenanceInvalid, UnsafePath, DestinationConflict, HeadlessEffectUnresolved,
        EffectOutcomeUnknown, HistoricalBindingUnproven, ContinuationBudgetExceeded,
        IdempotencyConflict, StaleOperationVersion, ContinuationCapacity, StorageUnavailable,
        RolloutHold, PreviewStale,
    }
    pub enum ContinuationNextAction {
        None, Inspect, AwaitWorker, RefreshPreview, ReadOperation, ExplicitReconcile, ResolveHold,
    }
    pub enum ContinuationCommandStatus { Accepted, Denied, Replayed }
    pub enum ReplayOf { Accepted, Denied }
}

// A deserialize_with field is required even for Option<T>: missing is not null.
fn required_nullable<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    Option::<T>::deserialize(d)
}

fn required_field<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    T::deserialize(d)
}

wire_structs! {
    pub struct ContinuationOperationSummary {
        pub operation_id: CanonicalUuid,
        pub phase: ContinuationPhase,
        pub version: OperationVersion,
        #[serde(deserialize_with = "required_nullable")]
        pub successor_run_id: Option<CanonicalUuid>,
    }
    pub struct ContinuationDenial {
        pub code: ContinuationReasonCode,
        pub message: Reason,
    }
}

macro_rules! validated_wire {
    (
        $(#[$meta:meta])*
        pub struct $name:ident ($wire:ident = $wire_str:literal) {
            $(
                $(#[$fmeta:meta])*
                pub $field:ident : $ty:ty,
            )*
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(try_from = $wire_str)]
        pub struct $name {
            $(pub $field: $ty,)*
        }

        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct $wire {
            $($(#[$fmeta])* $field: $ty,)*
        }

        impl TryFrom<$wire> for $name {
            type Error = WireError;
            fn try_from(v: $wire) -> Result<Self, Self::Error> {
                let result = Self { $($field: v.$field,)* };
                result.validate()?;
                Ok(result)
            }
        }
    };
}

validated_wire! {
    pub struct RunContinuationCommandResultV1 (CommandResultWire = "CommandResultWire") {
        pub schema_version: CommandResultSchema,
        pub status: ContinuationCommandStatus,
        pub caller_request_id: CallerRequestId,
        #[serde(deserialize_with = "required_nullable")]
        pub journal_id: Option<CanonicalUuid>,
        #[serde(deserialize_with = "required_nullable")]
        pub operation: Option<ContinuationOperationSummary>,
        #[serde(deserialize_with = "required_nullable")]
        pub denial: Option<ContinuationDenial>,
        pub next_action: ContinuationNextAction,
        #[serde(deserialize_with = "required_nullable")]
        pub replay_of: Option<ReplayOf>,
    }
}

impl RunContinuationCommandResultV1 {
    pub fn validate(&self) -> Result<(), WireError> {
        let original = match (self.status, self.replay_of) {
            (ContinuationCommandStatus::Accepted, None) => ReplayOf::Accepted,
            (ContinuationCommandStatus::Denied, None) => ReplayOf::Denied,
            (ContinuationCommandStatus::Replayed, Some(original)) => original,
            _ => return Err(WireError("inconsistent replay status")),
        };
        match original {
            ReplayOf::Accepted
                if self.operation.is_none()
                    || self.journal_id.is_none()
                    || self.denial.is_some() =>
            {
                return Err(WireError(
                    "accepted requires operation and journal, without denial",
                ))
            }
            ReplayOf::Denied if self.denial.is_none() => {
                return Err(WireError("denied requires denial"))
            }
            _ => {}
        }
        if let Some(operation) = &self.operation {
            if (operation.phase == ContinuationPhase::Activated)
                != operation.successor_run_id.is_some()
            {
                return Err(WireError("successor is present only after activation"));
            }
        } else if self.journal_id.is_some() {
            return Err(WireError(
                "no operation before reservation implies no journal",
            ));
        }
        Ok(())
    }

    /// Formatting only: the service must authenticate before revealing this replay.
    pub fn replayed(&self) -> Result<Self, WireError> {
        self.validate()?;
        let mut replay = self.clone();
        replay.replay_of = Some(match self.status {
            ContinuationCommandStatus::Accepted => ReplayOf::Accepted,
            ContinuationCommandStatus::Denied => ReplayOf::Denied,
            ContinuationCommandStatus::Replayed => self.replay_of.expect("validated replay"),
        });
        replay.status = ContinuationCommandStatus::Replayed;
        Ok(replay)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunCarryForwardPreviewStaleV1 {
    pub schema_version: PreviewStaleSchema,
    pub code: PreviewStaleCode,
    pub next_action: RefreshPreviewAction,
}

validated_wire! {
    /// A known preview hold before a complete source witness can be established.
    /// It carries no fabricated witness, digest, inventory or operation identity.
    pub struct RunCarryForwardPreviewHoldV1 (PreviewHoldWire = "PreviewHoldWire") {
        pub schema_version: PreviewHoldSchema,
        pub source_run_id: CanonicalUuid,
        pub holds: BoundedList<ContinuationDenial, 128>,
        pub next_action: ContinuationNextAction,
    }
}

impl RunCarryForwardPreviewHoldV1 {
    pub fn validate(&self) -> Result<(), WireError> {
        if self.holds.as_slice().is_empty() {
            return Err(WireError("preview hold requires at least one hold"));
        }
        if !matches!(
            self.next_action,
            ContinuationNextAction::Inspect
                | ContinuationNextAction::ResolveHold
                | ContinuationNextAction::RefreshPreview
        ) {
            return Err(WireError("invalid preview hold next action"));
        }
        Ok(())
    }
}

wire_structs! {
    pub struct P039TransportErrorV1 {
        pub schema_version: TransportErrorSchema,
        pub code: CommandOutcomeUnknownCode,
        pub next_action: ReplaySameRequestAction,
    }
    pub struct RunContinuationAdmissionV1 {
        pub schema_version: AdmissionSchema,
        pub enabled: bool,
        #[serde(deserialize_with = "required_nullable")]
        pub reason: Option<Reason>,
        pub fences_enforced: bool,
        pub reconcile_available: bool,
    }
}

wire_enums! {
    pub enum ExecutionDisposition {
        SourceReserved, SourceHistorical, SuccessorPendingReview, AbortedSourceBlocked,
    }
    pub enum VerificationStatus { Unverified, Pending, Verified, Failed, Unknown }
    pub enum ProjectionFreshness { Fresh, Stale, Unknown }
}

// Generate the same strict compact/detail fields without serde flatten, which
// weakens unknown/duplicate-field handling at security-sensitive boundaries.
macro_rules! readback_type {
    ($name:ident $(, $extra:ident: $ty:ty)*) => {
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(deny_unknown_fields)]
        pub struct $name {
            pub schema_version: ReadbackSchema,
            pub operation_id: CanonicalUuid,
            pub source_run_id: CanonicalUuid,
            #[serde(deserialize_with = "required_nullable")]
            pub successor_run_id: Option<CanonicalUuid>,
            pub phase: ReadbackPhase,
            pub version: OperationVersion,
            pub plan_sha256: ContentDigest,
            #[serde(deserialize_with = "required_nullable")]
            pub manifest_sha256: Option<ContentDigest>,
            pub execution_disposition: ExecutionDisposition,
            pub verification_status: VerificationStatus,
            pub holds: BoundedList<ContinuationDenial, 128>,
            pub next_actions: BoundedList<ContinuationNextAction, 8>,
            #[serde(deserialize_with = "required_nullable")]
            pub journal_id: Option<CanonicalUuid>,
            pub updated_at: chrono::DateTime<chrono::Utc>,
            pub projection_freshness: ProjectionFreshness,
            pub admission: RunContinuationAdmissionV1,
            $(#[serde(deserialize_with = "required_field")] pub $extra: $ty,)*
        }
        impl $name {
            /// Presentation eligibility only; never authorizes a mutation.
            pub fn actionable_next_actions(&self) -> &[ContinuationNextAction] {
                if self.phase.known().is_none() || self.projection_freshness != ProjectionFreshness::Fresh {
                    &[]
                } else { self.next_actions.as_slice() }
            }
        }
    };
}

readback_type!(RunContinuationCompactReadbackV1);
readback_type!(RunContinuationReadbackV1,
    manifest_page: BoundedList<CarryForwardEntryV1, 500>, next_cursor: Option<PageCursor>);

wire_enums! {
    pub enum HistoricalApprovalRelation { Bound, HistoricalBindingUnproven, NotApplicable }
}

wire_structs! {
    pub struct RunCarryForwardLinksV1 {
        pub schema_version: LinksSchema,
        #[serde(deserialize_with = "required_nullable")]
        pub incoming: Option<RunContinuationCompactReadbackV1>,
        #[serde(deserialize_with = "required_nullable")]
        pub outgoing: Option<RunContinuationCompactReadbackV1>,
    }
    pub struct CarryForwardHashedEntryV1 {
        pub entry_id: BoundedText<256>,
        pub source_namespace: BoundedText<256>,
        #[serde(deserialize_with = "required_nullable")]
        pub source_artifact_id: Option<CanonicalUuid>,
        pub logical_name: BoundedText<256>,
        pub source_relative_path: RelativePath,
        pub sha256: ContentDigest,
        pub bytes: u64,
        pub mode: u32,
        #[serde(deserialize_with = "required_nullable")]
        pub source_contract: Option<BoundedText<256>>,
        #[serde(deserialize_with = "required_nullable")]
        pub source_schema_version: Option<BoundedText<256>>,
        pub target_logical_name: BoundedText<256>,
        pub reason: Reason,
        pub historical_approval_relation: HistoricalApprovalRelation,
    }
    pub struct CarryForwardExcludedEntryV1 {
        pub entry_id: BoundedText<256>,
        pub source_namespace: BoundedText<256>,
        #[serde(deserialize_with = "required_nullable")]
        pub source_artifact_id: Option<CanonicalUuid>,
        pub logical_name: BoundedText<256>,
        pub source_relative_path: RelativePath,
        pub reason: Reason,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case", deny_unknown_fields)]
pub enum CarryForwardEntryV1 {
    ExecutionSeed(CarryForwardHashedEntryV1),
    ReferenceOnly(CarryForwardHashedEntryV1),
    PreserveOnly(CarryForwardHashedEntryV1),
    Excluded(CarryForwardExcludedEntryV1),
}

validated_string_newtype!(
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    GitObjectId,
    |value| {
        if !matches!(value.len(), 40 | 64)
            || !value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            Err(WireError("canonical Git object ID required"))
        } else {
            Ok(())
        }
    }
);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u64", into = "u64")]
pub struct BoundedCount<const MAX: u64>(u64);

impl<const MAX: u64> TryFrom<u64> for BoundedCount<MAX> {
    type Error = WireError;
    fn try_from(value: u64) -> Result<Self, Self::Error> {
        if value > MAX {
            return Err(WireError("count exceeds ceiling"));
        }
        Ok(Self(value))
    }
}

impl<const MAX: u64> BoundedCount<MAX> {
    pub fn get(self) -> u64 {
        self.0
    }
}

impl<const MAX: u64> From<BoundedCount<MAX>> for u64 {
    fn from(value: BoundedCount<MAX>) -> Self {
        value.0
    }
}

wire_structs! {
    pub struct DirectoryIdentityV1 {
        pub root: BoundedText<256>,
        pub device: u64,
        pub inode: u64,
    }
    pub struct SourceWitnessV1 {
        pub workflow_snapshot_hash: ContentDigest,
        pub catalog_snapshot_hash: ContentDigest,
        pub stage_execution_id: CanonicalUuid,
        pub cursor: BoundedText<4096>,
        pub journal_ids: BoundedList<CanonicalUuid, 128>,
        pub approval_ids: BoundedList<CanonicalUuid, 128>,
        pub artifact_generation_ids: BoundedList<CanonicalUuid, 128>,
        pub idea_sha256: ContentDigest,
        pub head: GitObjectId,
        pub tree: GitObjectId,
        pub index_sha256: ContentDigest,
        pub content_sha256: ContentDigest,
        pub directory_identities: BoundedList<DirectoryIdentityV1, 128>,
        pub settled_ownership_effect_sha256: ContentDigest,
    }
    /// Detailed inventories remain in the canonical plan/manifest, not this summary.
    pub struct WorkspaceSnapshotSummaryV1 {
        pub base_branch: BoundedText<4096>,
        pub base_revision: GitObjectId,
        pub head: GitObjectId,
        pub staged_patch_sha256: ContentDigest,
        pub unstaged_patch_sha256: ContentDigest,
        pub inventory_sha256: ContentDigest,
        pub untracked_count: BoundedCount<50000>,
        pub deleted_count: BoundedCount<50000>,
        pub link_count: BoundedCount<50000>,
        pub target_content_sha256: ContentDigest,
    }
    pub struct CapabilityDeltaV1 {
        pub added: BoundedList<BoundedText<256>, 128>,
        pub removed: BoundedList<BoundedText<256>, 128>,
        pub sha256: ContentDigest,
    }
    pub struct CarryForwardLimitsV1 {
        pub max_entries: BoundedCount<50000>,
        pub max_preservation_bytes: BoundedCount<2147483648>,
        pub max_file_bytes: BoundedCount<268435456>,
        pub max_reference_artifacts:
            BoundedCount<{ crate::run_carry_forward::MAX_REFERENCE_ARTIFACTS as u64 }>,
        pub max_request_bytes: BoundedCount<1048576>,
        pub max_summary_bytes: BoundedCount<65536>,
        pub default_page_size: PageLimit,
        pub max_page_size: PageLimit,
        pub streaming_buffer_bytes: BoundedCount<1048576>,
    }
    pub struct RunCarryForwardPlanSummaryV1 {
        pub source_run_id: CanonicalUuid,
        pub source_witness: SourceWitnessV1,
        pub target: CarryForwardTarget,
        pub profile: CarryForwardProfile,
        pub selection: CarryForwardSelection,
        pub workspace_snapshot: WorkspaceSnapshotSummaryV1,
        pub capability_delta: CapabilityDeltaV1,
        pub holds: BoundedList<ContinuationDenial, 128>,
        pub limits: CarryForwardLimitsV1,
    }
    pub struct RunCarryForwardPreviewPageV1 {
        pub schema_version: PreviewPageSchema,
        #[serde(deserialize_with = "bounded_summary")]
        pub plan_summary: RunCarryForwardPlanSummaryV1,
        pub entries: BoundedList<CarryForwardEntryV1, 500>,
        pub entry_count: BoundedCount<50000>,
        /// Digest of the entire canonical plan, never the page or cursor.
        pub plan_sha256: ContentDigest,
        #[serde(deserialize_with = "required_nullable")]
        pub next_cursor: Option<PageCursor>,
    }
}

impl Default for CarryForwardLimitsV1 {
    fn default() -> Self {
        Self {
            max_entries: BoundedCount(50000),
            max_preservation_bytes: BoundedCount(2147483648),
            max_file_bytes: BoundedCount(268435456),
            max_reference_artifacts: BoundedCount(
                crate::run_carry_forward::MAX_REFERENCE_ARTIFACTS as u64,
            ),
            max_request_bytes: BoundedCount(1048576),
            max_summary_bytes: BoundedCount(65536),
            default_page_size: PageLimit(100),
            max_page_size: PageLimit(500),
            streaming_buffer_bytes: BoundedCount(1048576),
        }
    }
}

fn bounded_summary<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<RunCarryForwardPlanSummaryV1, D::Error> {
    let summary = RunCarryForwardPlanSummaryV1::deserialize(d)?;
    let bytes = serde_json::to_vec(&summary).map_err(de::Error::custom)?;
    if bytes.len() > MAX_SUMMARY_BYTES {
        return Err(de::Error::custom("summary exceeds 64 KiB"));
    }
    Ok(summary)
}
