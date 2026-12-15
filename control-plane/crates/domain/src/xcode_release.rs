//! Bounded R4 release validation. No filesystem, host access or release authority.
//!
//! Evidence is a redacted structured assertion supplied by a trusted collector,
//! not an Apple payload or a cryptographic attestation. Hashes detect changed
//! bytes, not a dishonest collector. The caller independently pins candidate
//! identities, admitted workflow routes and the durable unresolved count.

use crate::xcode_contract::{
    canonical_digest, parse_unique_json, trust_policy_digest, MAX_SAFE_INTEGER, TRUST_POLICY_ID,
};
use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_RECEIPT_BYTES: usize = 256 * 1024;
pub const MAX_EVIDENCE_BYTES: usize = 256 * 1024;
pub const MAX_EVIDENCE_FILES: usize = 128;
pub const MAX_TOTAL_EVIDENCE_BYTES: usize = 4 * 1024 * 1024;
const MAX_CAPABILITIES: usize = 128;
const MAX_REFS: usize = 32;

const H: EvidenceKind = EvidenceKind::InstalledHost;
const F: EvidenceKind = EvidenceKind::Fixture;
const G: EvidenceKind = EvidenceKind::RepositoryGate;

/// Closed R4 proof vocabulary. A path-presence observation cannot provide the
/// initial ID/path proof; fixture observations cannot provide installed proof.
const CHECKS: &[(&str, EvidenceKind, &[&str])] = &[
    ("ide_absent", H, &["ide_absent_before_and_after"]),
    (
        "packaged_launch_identity",
        H,
        &["packaged_signing_and_launch_chain"],
    ),
    (
        "consent_scope",
        H,
        &[
            "exact_principal_and_folder",
            "global_permission_disabled",
            "no_automatic_grants",
        ],
    ),
    (
        "cold_start",
        H,
        &["selected_service_acquired", "foreign_clients_untouched"],
    ),
    ("warm_attach", H, &["no_ide_or_service_restart"]),
    (
        "project_binding",
        H,
        &[
            "initial_structured_id_and_exact_path",
            "same_service_generation",
            "fresh_exact_path_presence",
            "explicit_id_read_via_broker_lease",
        ],
    ),
    (
        "foreign_project_rejection",
        F,
        &["foreign_selectors_handles_paths_denied_via_lease"],
    ),
    (
        "trusted_project_admission",
        F,
        &[
            "operator_trust_pins_root_project_uid_installation_generation_mapping",
            "evaluated_permissions_and_tool_allowlist",
            "absent_revoked_mismatched_authority_denied",
        ],
    ),
    (
        "scope_controls",
        F,
        &[
            "closed_tested_adapters",
            "explicit_bound_ids_and_path_handle_rules",
            "fresh_drift_checks",
            "unknown_default_prose_and_close_reopen_denied",
            "blind_interval_and_external_references_acknowledged",
        ],
    ),
    (
        "reuse_revalidation",
        F,
        &["stale_project_service_policy_denied_before_prompt"],
    ),
    (
        "broker_shim_exclusion",
        F,
        &["shared_coordinator", "concurrent_effect_dispatch_excluded"],
    ),
    (
        "restart_recovery",
        F,
        &[
            "stale_leases_invalidated",
            "uncertainty_restored",
            "zero_automatic_replay",
        ],
    ),
    (
        "effect_dedupe",
        F,
        &[
            "repeat_nonce_and_new_key_zero_second_dispatch",
            "fault_boundaries_and_journal_transitions",
        ],
    ),
    (
        "public_redaction",
        F,
        &["health_and_errors_no_private_details"],
    ),
    ("mixed_versions", F, &["old_new_clients_and_future_values"]),
    (
        "canonical_gates",
        G,
        &["required_gates_passed", "remote_only_ui_policy"],
    ),
    (
        "required_capabilities",
        F,
        &["frozen_workflow_inventory_and_admitted_routes"],
    ),
];

const IDENTITY_KEYS: &[&str] = &[
    "release_id",
    "source_commit",
    "source_content_digest",
    "app",
    "daemon",
    "xcode",
    "launch_identity",
    "service_generation",
    "contract",
    "consent_identity",
];

// Each identity object is closed. All fields are required strings under R4.
const IDENTITY_FIELDS: &[(&str, &[&str])] = &[
    (
        "app",
        &[
            "version",
            "build",
            "bundle_id",
            "signing_team",
            "designated_requirement_digest",
            "artifact_digest",
        ],
    ),
    (
        "daemon",
        &[
            "version",
            "build_sha",
            "artifact_digest",
            "signing_requirement_digest",
            "db_schema_version",
        ],
    ),
    (
        "xcode",
        &[
            "version",
            "build",
            "toolchain_identity_digest",
            "service_bundle_id",
            "service_build",
        ],
    ),
    (
        "launch_identity",
        &[
            "mode",
            "uid_pseudonym",
            "daemon_executable_digest",
            "bridge_executable_digest",
            "daemon_signing_requirement_digest",
            "bridge_signing_requirement_digest",
        ],
    ),
    (
        "service_generation",
        &[
            "boot_identity",
            "start_identity",
            "pid",
            "bundle_identity_digest",
            "executable_identity_digest",
        ],
    ),
    (
        "contract",
        &[
            "manifest_digest",
            "schema_bundle_digest",
            "effective_policy_digest",
            "binding_digest",
            "trust_policy_id",
            "trust_policy_digest",
        ],
    ),
];

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseVerdict {
    Pass,
    Hold,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum HoldReason {
    IdentityMismatch,
    MissingEvidence,
    EvidenceMismatch,
    IncompleteChecks,
    CapabilityCoverage,
    Consent,
    DevelopmentLaunch,
    UnresolvedAttempts,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReleaseValidation {
    pub verdict: ReleaseVerdict,
    pub holds: BTreeSet<HoldReason>,
}

/// Errors deliberately contain no caller-controlled text or paths.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ReleaseError {
    #[error("Release validation input exceeds its bound.")]
    InputTooLarge,
    #[error("Release receipt does not match the R4 schema.")]
    InvalidReceipt,
    #[error("Candidate release context is invalid.")]
    InvalidCandidate,
    #[error("Release evidence does not match the R4 schema.")]
    InvalidEvidence,
    #[error("Release input contains forbidden unredacted content.")]
    RedactionViolation,
    #[error("Release receipt digest does not match.")]
    ReceiptDigestMismatch,
    #[error("Declared release verdict does not match validation.")]
    VerdictMismatch,
}

/// Independently assembled candidate identity and frozen workflow requirements.
/// Callers must derive artifact digests and journal counts from trusted readback,
/// never by copying the receipt being validated.
#[derive(Clone, Debug)]
pub struct ReleaseCandidate {
    pub identity: Value,
    pub required_capabilities: Value,
    pub unresolved_attempt_count: u64,
}

impl ReleaseCandidate {
    pub fn source_identity_digest(&self) -> Result<String, ReleaseError> {
        validate_candidate(self)?;
        canonical_digest(
            "cw.xcode.release-source.v1",
            &serde_json::json!({"identity": self.identity,
                "required_capabilities": self.required_capabilities}),
        )
        .map_err(|_| ReleaseError::InvalidCandidate)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pass,
    Fail,
    Unknown,
    NotRun,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityRoute {
    HeadlessMcp,
    CanonicalGate,
    ExistingFilesystem,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    Fixture,
    InstalledHost,
    RepositoryGate,
}

macro_rules! release_structs {
    ($($(#[$m:meta])* pub struct $name:ident { $($body:tt)* })*) => {
        $(
            $(#[$m])*
            #[derive(Clone, Debug, Serialize, Deserialize)]
            #[serde(deny_unknown_fields)]
            pub struct $name { $($body)* }
        )*
    };
}

release_structs! {
    pub struct ReleaseCheck {
        pub status: CheckStatus,
        pub observed_at: String,
        pub evidence_refs: Vec<String>,
        pub details: String,
        pub source_identity_digest: String,
    }
    pub struct ReleaseCapability {
        pub capability: String,
        pub required_by: String,
        pub route: CapabilityRoute,
        pub status: CheckStatus,
        pub evidence_refs: Vec<String>,
    }
    pub struct RequiredCapability {
        pub capability: String,
        pub required_by: String,
        pub admitted_routes: Vec<CapabilityRoute>,
    }
    pub struct EvidenceCheck {
        pub status: CheckStatus,
        pub assertions: Vec<String>,
    }
    pub struct EvidenceCapability {
        pub capability: String,
        pub required_by: String,
        pub route: CapabilityRoute,
        pub status: CheckStatus,
    }
    /// Redacted collector envelope. Its kind is provenance supplied by the caller,
    /// not something this filesystem-free validator can independently establish.
    pub struct ReleaseEvidence {
        pub schema_version: u32,
        pub contract_revision: u32,
        pub source_identity_digest: String,
        pub observed_at: String,
        pub kind: EvidenceKind,
        pub checks: BTreeMap<String, EvidenceCheck>,
        pub capabilities: Vec<EvidenceCapability>,
    }
}

fn ensure(cond: bool, err: ReleaseError) -> Result<(), ReleaseError> {
    cond.then_some(()).ok_or(err)
}

fn has_dups<T: Ord>(items: &[T]) -> bool {
    items.iter().collect::<BTreeSet<_>>().len() != items.len()
}

/// Validates only bounded bytes and independently supplied expected identities.
/// No receipt or evidence files are created, repaired, relabelled or published.
pub fn validate_release_receipt(
    receipt: &[u8],
    candidate: &ReleaseCandidate,
    evidence: &BTreeMap<String, Vec<u8>>,
) -> Result<ReleaseValidation, ReleaseError> {
    ensure(
        receipt.len() <= MAX_RECEIPT_BYTES && evidence.len() <= MAX_EVIDENCE_FILES,
        ReleaseError::InputTooLarge,
    )?;
    let mut total = 0usize;
    for bytes in evidence.values() {
        total = total
            .checked_add(bytes.len())
            .ok_or(ReleaseError::InputTooLarge)?;
        ensure(
            bytes.len() <= MAX_EVIDENCE_BYTES && total <= MAX_TOTAL_EVIDENCE_BYTES,
            ReleaseError::InputTooLarge,
        )?;
    }
    let error = ReleaseError::InvalidReceipt;
    let required = validate_candidate(candidate)?;
    let source = candidate.source_identity_digest()?;
    let value = parse_unique_json(receipt).map_err(|_| error)?;
    const ROOT_KEYS: &[&str] = &[
        "schema_version",
        "release_id",
        "source_commit",
        "source_content_digest",
        "generated_at",
        "app",
        "daemon",
        "xcode",
        "launch_identity",
        "service_generation",
        "contract",
        "consent",
        "capabilities",
        "checks",
        "unresolved_attempt_count",
        "evidence_manifest",
        "verdict",
        "receipt_digest",
    ];
    let root = object(&value, ROOT_KEYS, error)?;
    ensure(root["schema_version"].as_u64() == Some(1), error)?;
    let receipt_hash = digest_value(&root["receipt_digest"], error)?;
    let mut unhashed = root.clone();
    unhashed.remove("receipt_digest");
    ensure(
        canonical_digest("cw.xcode.receipt.v1", &Value::Object(unhashed)).map_err(|_| error)?
            == receipt_hash,
        ReleaseError::ReceiptDigestMismatch,
    )?;
    let generated_at = timestamp(string(&root["generated_at"], error)?, error)?;
    validate_identity_fields(root, error)?;
    let consent = object(
        &root["consent"],
        &[
            "status",
            "principal_digest",
            "folder_scope_digest",
            "evidence_ref",
        ],
        error,
    )?;
    digest_value(&consent["principal_digest"], error)?;
    digest_value(&consent["folder_scope_digest"], error)?;
    let consent_status = string(&consent["status"], error)?;
    ensure(
        ["approved", "denied", "unknown"].contains(&consent_status),
        error,
    )?;
    let consent_ref = string(&consent["evidence_ref"], error)?;
    evidence_path(consent_ref, error)?;
    let checks: BTreeMap<String, ReleaseCheck> = decode(&root["checks"], error)?;
    ensure(
        checks.len() == CHECKS.len() && CHECKS.iter().all(|(n, _, _)| checks.contains_key(*n)),
        error,
    )?;
    for check in checks.values() {
        timestamp(&check.observed_at, error)?;
        digest_text(&check.source_identity_digest, error)?;
        redacted_details(&check.details)?;
        validate_refs(&check.evidence_refs, error)?;
    }
    let capabilities: Vec<ReleaseCapability> = decode(&root["capabilities"], error)?;
    validate_capabilities(
        capabilities.iter().map(|c| (&c.capability, &c.required_by)),
        error,
    )?;
    for row in &capabilities {
        validate_refs(&row.evidence_refs, error)?;
    }
    let unresolved = root["unresolved_attempt_count"]
        .as_u64()
        .filter(|n| *n <= MAX_SAFE_INTEGER)
        .ok_or(error)?;
    let declared: ReleaseVerdict = decode(&root["verdict"], error)?;
    let manifest = root["evidence_manifest"]
        .as_object()
        .filter(|m| m.len() <= MAX_EVIDENCE_FILES)
        .ok_or(error)?;
    for (path, hash) in manifest {
        evidence_path(path, error)?;
        digest_value(hash, error)?;
    }

    let mut holds = BTreeSet::new();
    let id_mismatch = IDENTITY_KEYS
        .iter()
        .filter(|k| **k != "consent_identity")
        .any(|k| root[*k] != candidate.identity[*k])
        || ["principal_digest", "folder_scope_digest"]
            .iter()
            .any(|k| consent[*k] != candidate.identity["consent_identity"][*k]);
    if id_mismatch {
        holds.insert(HoldReason::IdentityMismatch);
    }
    if consent_status != "approved" {
        holds.insert(HoldReason::Consent);
    }
    if root["launch_identity"]["mode"] != "packaged" {
        holds.insert(HoldReason::DevelopmentLaunch);
    }
    if unresolved != 0
        || candidate.unresolved_attempt_count != 0
        || unresolved != candidate.unresolved_attempt_count
    {
        holds.insert(HoldReason::UnresolvedAttempts);
    }

    // Validate every supplied envelope, including extras, before retaining only
    // digest-matching manifest entries. Extra bytes cannot silently provide proof.
    let mut admitted = BTreeMap::new();
    for (path, bytes) in evidence {
        evidence_path(path, ReleaseError::InvalidEvidence)?;
        let obs = validate_evidence(bytes)?;
        let digest_ok = manifest
            .get(path)
            .is_some_and(|h| *h == format!("{:x}", Sha256::digest(bytes)));
        let fresh_ok = obs.source_identity_digest == source
            && timestamp(&obs.observed_at, ReleaseError::InvalidEvidence)? <= generated_at;
        if !digest_ok || !fresh_ok {
            holds.insert(HoldReason::EvidenceMismatch);
            continue;
        }
        admitted.insert(path.as_str(), obs);
    }
    if manifest
        .keys()
        .any(|path| !admitted.contains_key(path.as_str()))
    {
        holds.insert(HoldReason::MissingEvidence);
    }
    let mut referenced = BTreeSet::from([consent_ref]);
    for (name, kind, assertions) in CHECKS {
        let check = &checks[*name];
        referenced.extend(check.evidence_refs.iter().map(String::as_str));
        let check_time = timestamp(&check.observed_at, error)?;
        let mut covered = BTreeSet::new();
        let mut matched = !check.evidence_refs.is_empty();
        for path in &check.evidence_refs {
            match admitted.get(path.as_str()) {
                Some(obs)
                    if obs.kind == *kind && timestamp(&obs.observed_at, error)? <= check_time =>
                {
                    if let Some(p) = obs
                        .checks
                        .get(*name)
                        .filter(|p| p.status == CheckStatus::Pass)
                    {
                        covered.extend(p.assertions.iter().map(String::as_str));
                    } else {
                        matched = false;
                    }
                }
                _ => matched = false,
            }
        }
        if check.status != CheckStatus::Pass
            || check.source_identity_digest != source
            || check_time > generated_at
            || !matched
            || assertions.iter().any(|a| !covered.contains(a))
        {
            holds.insert(HoldReason::IncompleteChecks);
        }
        if check.source_identity_digest != source {
            holds.insert(HoldReason::IdentityMismatch);
        }
    }
    if !checks["consent_scope"]
        .evidence_refs
        .iter()
        .any(|r| r == consent_ref)
        || !admitted.get(consent_ref).is_some_and(|e| {
            e.kind == EvidenceKind::InstalledHost
                && e.checks
                    .get("consent_scope")
                    .is_some_and(|c| c.status == CheckStatus::Pass)
        })
    {
        holds.insert(HoldReason::Consent);
    }
    if capabilities.len() != required.len() {
        holds.insert(HoldReason::CapabilityCoverage);
    }
    for row in &capabilities {
        referenced.extend(row.evidence_refs.iter().map(String::as_str));
        let req = required
            .iter()
            .find(|r| r.capability == row.capability && r.required_by == row.required_by);
        let route_kind = match row.route {
            CapabilityRoute::HeadlessMcp | CapabilityRoute::ExistingFilesystem => {
                EvidenceKind::InstalledHost
            }
            CapabilityRoute::CanonicalGate => EvidenceKind::RepositoryGate,
        };
        let covered = !row.evidence_refs.is_empty()
            && row.evidence_refs.iter().all(|path| {
                admitted.get(path.as_str()).is_some_and(|e| {
                    e.kind == route_kind
                        && e.capabilities.iter().any(|c| {
                            c.capability == row.capability
                                && c.required_by == row.required_by
                                && c.route == row.route
                                && c.status == CheckStatus::Pass
                        })
                })
            });
        if row.status != CheckStatus::Pass
            || !req.is_some_and(|r| r.admitted_routes.contains(&row.route))
            || !covered
        {
            holds.insert(HoldReason::CapabilityCoverage);
        }
    }
    if referenced.iter().any(|p| !admitted.contains_key(p))
        || manifest.keys().any(|p| !referenced.contains(p.as_str()))
    {
        holds.insert(HoldReason::MissingEvidence);
    }
    let verdict = if holds.is_empty() {
        ReleaseVerdict::Pass
    } else {
        ReleaseVerdict::Hold
    };
    ensure(declared == verdict, ReleaseError::VerdictMismatch)?;
    Ok(ReleaseValidation { verdict, holds })
}

fn validate_candidate(
    candidate: &ReleaseCandidate,
) -> Result<Vec<RequiredCapability>, ReleaseError> {
    let error = ReleaseError::InvalidCandidate;
    bound_value(&candidate.identity, 0)?;
    bound_value(&candidate.required_capabilities, 0)?;
    let identity = object(&candidate.identity, IDENTITY_KEYS, error)?;
    validate_identity_fields(identity, error)?;
    let consent = object(
        &identity["consent_identity"],
        &["principal_digest", "folder_scope_digest"],
        error,
    )?;
    consent
        .values()
        .try_for_each(|v| digest_value(v, error).map(|_| ()))?;
    let required: Vec<RequiredCapability> = decode(&candidate.required_capabilities, error)?;
    validate_capabilities(
        required.iter().map(|r| (&r.capability, &r.required_by)),
        error,
    )?;
    for row in &required {
        ensure(
            row.admitted_routes.len() <= 3 && !has_dups(&row.admitted_routes),
            error,
        )?;
    }
    ensure(
        candidate.unresolved_attempt_count <= MAX_SAFE_INTEGER,
        error,
    )?;
    Ok(required)
}

fn validate_identity_fields(
    root: &Map<String, Value>,
    error: ReleaseError,
) -> Result<(), ReleaseError> {
    label(string(&root["release_id"], error)?, error)?;
    hex(string(&root["source_commit"], error)?, &[40, 64], error)?;
    digest_value(&root["source_content_digest"], error)?;
    for (name, keys) in IDENTITY_FIELDS {
        for (key, value) in object(&root[*name], keys, error)? {
            let text = string(value, error)?;
            if key.ends_with("_digest") {
                digest_text(text, error)?;
            } else if key == "build_sha" {
                hex(text, &[40, 64], error)?;
            } else if key == "pid" || key == "db_schema_version" {
                ensure(
                    !text.is_empty()
                        && text.len() <= 10
                        && !text.starts_with('0')
                        && text.bytes().all(|c| c.is_ascii_digit())
                        && text.parse::<u32>().is_ok(),
                    error,
                )?;
            } else {
                label(text, error)?;
            }
        }
    }
    ensure(
        ["packaged", "development"].contains(&string(&root["launch_identity"]["mode"], error)?)
            && root["contract"]["trust_policy_id"] == TRUST_POLICY_ID
            && root["contract"]["trust_policy_digest"]
                == trust_policy_digest().map_err(|_| error)?,
        error,
    )
}

fn validate_evidence(bytes: &[u8]) -> Result<ReleaseEvidence, ReleaseError> {
    let error = ReleaseError::InvalidEvidence;
    let obs: ReleaseEvidence = decode(&parse_unique_json(bytes).map_err(|_| error)?, error)?;
    ensure(
        obs.schema_version == 1 && obs.contract_revision == 4 && obs.checks.len() <= CHECKS.len(),
        error,
    )?;
    digest_text(&obs.source_identity_digest, error)?;
    timestamp(&obs.observed_at, error)?;
    for (name, check) in &obs.checks {
        let (_, _, allowed) = CHECKS.iter().find(|(n, _, _)| n == name).ok_or(error)?;
        ensure(
            check.assertions.len() <= allowed.len()
                && !has_dups(&check.assertions)
                && check
                    .assertions
                    .iter()
                    .all(|a| allowed.contains(&a.as_str())),
            error,
        )?;
    }
    validate_capabilities(
        obs.capabilities
            .iter()
            .map(|c| (&c.capability, &c.required_by)),
        error,
    )?;
    Ok(obs)
}

fn validate_capabilities<'a>(
    rows: impl Iterator<Item = (&'a String, &'a String)>,
    error: ReleaseError,
) -> Result<(), ReleaseError> {
    let mut seen = BTreeSet::new();
    for (cap, req) in rows {
        label(cap, error)?;
        label(req, error)?;
        ensure(
            seen.insert((cap, req)) && seen.len() <= MAX_CAPABILITIES,
            error,
        )?;
    }
    Ok(())
}

fn object<'a>(
    value: &'a Value,
    keys: &[&str],
    error: ReleaseError,
) -> Result<&'a Map<String, Value>, ReleaseError> {
    let obj = value.as_object().ok_or(error)?;
    ensure(
        obj.len() == keys.len() && keys.iter().all(|k| obj.contains_key(*k)),
        error,
    )?;
    Ok(obj)
}

fn decode<T: serde::de::DeserializeOwned>(
    value: &Value,
    error: ReleaseError,
) -> Result<T, ReleaseError> {
    serde_json::from_value(value.clone()).map_err(|_| error)
}

fn string(value: &Value, error: ReleaseError) -> Result<&str, ReleaseError> {
    value.as_str().ok_or(error)
}

fn hex(value: &str, lengths: &[usize], error: ReleaseError) -> Result<(), ReleaseError> {
    ensure(
        lengths.contains(&value.len())
            && value
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
        error,
    )
}

fn digest_text(value: &str, error: ReleaseError) -> Result<(), ReleaseError> {
    hex(value, &[64], error)
}

fn digest_value(value: &Value, error: ReleaseError) -> Result<&str, ReleaseError> {
    let text = string(value, error)?;
    digest_text(text, error)?;
    Ok(text)
}

fn timestamp(value: &str, error: ReleaseError) -> Result<DateTime<FixedOffset>, ReleaseError> {
    ensure(
        value.len() <= 35
            && (value.ends_with('Z') || value.ends_with("+00:00"))
            && value.contains('T'),
        error,
    )?;
    let time = DateTime::parse_from_rfc3339(value).map_err(|_| error)?;
    ensure(time.offset().local_minus_utc() == 0, error)?;
    Ok(time)
}

fn label(value: &str, error: ReleaseError) -> Result<(), ReleaseError> {
    ensure(
        !value.is_empty()
            && value.len() <= 128
            && value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            && value.as_bytes()[0].is_ascii_alphanumeric()
            && !["latest", "unknown", "none", "null", "na", "n-a", "pending"]
                .contains(&value.to_ascii_lowercase().as_str()),
        error,
    )?;
    reject_secret(value)
}

fn evidence_path(value: &str, error: ReleaseError) -> Result<(), ReleaseError> {
    ensure(!value.is_empty() && value.len() <= 256, error)?;
    value.split('/').try_for_each(|part| label(part, error))
}

fn validate_refs(refs: &[String], error: ReleaseError) -> Result<(), ReleaseError> {
    ensure(refs.len() <= MAX_REFS && !has_dups(refs), error)?;
    refs.iter().try_for_each(|path| evidence_path(path, error))
}

fn reject_secret(value: &str) -> Result<(), ReleaseError> {
    const FORBIDDEN: &[&str] = &[
        "bearer",
        "token",
        "password",
        "secret",
        "private key",
        "private_key",
        "-----begin",
        "sk-",
        "ghp_",
        "github_pat_",
        "eyj",
    ];
    let lower = value.to_ascii_lowercase();
    ensure(
        !FORBIDDEN.iter().any(|f| lower.contains(f)),
        ReleaseError::RedactionViolation,
    )
}

fn redacted_details(value: &str) -> Result<(), ReleaseError> {
    ensure(
        !value.is_empty()
            && value.len() <= 512
            && value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b" .,_-()'".contains(&c))
            && !value.split_whitespace().any(|w| w.len() > 64),
        ReleaseError::RedactionViolation,
    )?;
    reject_secret(value)
}

fn bound_value(value: &Value, depth: usize) -> Result<usize, ReleaseError> {
    ensure(depth <= 16, ReleaseError::InputTooLarge)?;
    let mut size = 1usize;
    match value {
        Value::String(s) => size = s.len(),
        Value::Array(vals) => {
            ensure(vals.len() <= MAX_CAPABILITIES, ReleaseError::InputTooLarge)?;
            for v in vals {
                size = size.saturating_add(bound_value(v, depth + 1)?);
            }
        }
        Value::Object(vals) => {
            ensure(vals.len() <= MAX_CAPABILITIES, ReleaseError::InputTooLarge)?;
            for (k, v) in vals {
                size = size
                    .saturating_add(k.len())
                    .saturating_add(bound_value(v, depth + 1)?);
            }
        }
        _ => {}
    }
    ensure(size <= MAX_RECEIPT_BYTES, ReleaseError::InputTooLarge)?;
    Ok(size)
}
