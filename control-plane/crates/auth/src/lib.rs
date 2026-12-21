use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, RwLock};

// P029: PrincipalClass is canonically defined in domain::commands.
// Re-export here so downstream crates that use auth::PrincipalClass keep working.
// boundary-no-op: pure internal refactor of auth helpers and unit tests; capability, caller-class, and boundary rules are unchanged.
pub use domain::{CapabilityToolId, PrincipalClass, ResourceTemplateId};

/// P081 Phase 1: boundary matrix fixture loading and validation.
pub mod boundary;
pub mod review_context;

#[cfg(test)]
mod p039_tests;

// ── P081 Phase 2: CallerClass and CallerContext ──────────────────────────

/// P081 Phase 2: Request-scoped caller classification derived from principal,
/// token, transport, and surface policy. Not stored in principal table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallerClass {
    UiOperator,
    AgentOperator,
    Automation,
    Observer,
    DeveloperBreakGlass,
}

impl CallerClass {
    pub fn as_str(&self) -> &'static str {
        match self {
            CallerClass::UiOperator => "ui_operator",
            CallerClass::AgentOperator => "agent_operator",
            CallerClass::Automation => "automation",
            CallerClass::Observer => "observer",
            CallerClass::DeveloperBreakGlass => "developer_break_glass",
        }
    }
}

impl std::fmt::Display for CallerClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// P081 Phase 2: Request-scoped caller context derived at auth resolution time.
/// transport is a string matching the boundary matrix transport enum values.
#[derive(Debug, Clone)]
pub struct CallerContext {
    pub principal_id: String,
    pub principal_class: PrincipalClass,
    pub caller_class: CallerClass,
    pub transport: String,
    pub token_id: Option<String>,
    pub request_id: Option<String>,
}

/// P081 Phase 2/3: Derive the CallerClass from a resolved principal.
/// Checks caller_class_override first (v3 principals), then falls back to
/// PrincipalClass-based derivation. Caller-supplied provenance never overrides
/// the stored principal-table entry; PrincipalClass remains the persisted identity truth.
///
/// Derivation rules:
/// - v3 explicit override: automation, developer_break_glass, or any CallerClass
/// - Observer principal → observer
/// - Operator principal → ui_operator (GraphQL surface is the governed UI boundary)
/// - Agent principal → agent_operator
pub fn derive_caller_class(principal: &Principal) -> CallerClass {
    if let Some(ref cc) = principal.caller_class_override {
        return cc.clone();
    }
    derive_caller_class_from_principal_class(&principal.class)
}

/// P081 Phase 3: Derive CallerClass directly from PrincipalClass.
/// Used for GraphQL request context where only the class is available without
/// a full Principal object. Operator principals on GraphQL are ui_operator.
pub fn derive_caller_class_from_principal_class(class: &PrincipalClass) -> CallerClass {
    match class {
        PrincipalClass::Operator => CallerClass::UiOperator,
        PrincipalClass::Agent => CallerClass::AgentOperator,
        PrincipalClass::Observer => CallerClass::Observer,
        // read_only_operator: treated as Observer for routing; capability matrix controls access.
        PrincipalClass::ReadOnlyOperator => CallerClass::Observer,
    }
}

/// P081 Phase 3: Derive CallerClass for MCP transports from a resolved Principal.
///
/// Checks caller_class_override first so v3 automation and developer_break_glass
/// principals reach their matrix rows. Operator principals on MCP are classified
/// as agent_operator; ui_operator is reserved for the Swift UI connecting via GraphQL.
pub fn derive_caller_class_for_mcp(principal: &Principal) -> CallerClass {
    if let Some(ref cc) = principal.caller_class_override {
        return cc.clone();
    }
    match &principal.class {
        PrincipalClass::Operator | PrincipalClass::Agent => CallerClass::AgentOperator,
        PrincipalClass::Observer | PrincipalClass::ReadOnlyOperator => CallerClass::Observer,
    }
}

/// Validate that a raw token (without "Bearer " prefix) meets the P081 length
/// and character-set requirements. Used by MCP stdio where no HTTP header is present.
pub fn validate_raw_token(token: &str) -> bool {
    token.len() >= 32 && token.len() <= 4096 && token.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

/// P080 Phase 1: Check whether a principal is authorized to access a specific run_id.
///
/// For restricted principals (Agent, ReadOnlyOperator):
/// - Must have an explicit `run_scope` configured. Without one, returns
///   `Err("auth_scope_required: ...")` — fail-closed to prevent cross-run disclosure
///   via caller-supplied run_id (SEC-P080-001).
/// - With a non-empty `run_scope`, `run_id` must be in the scope set →
///   `Ok(())` or `Err(auth_scope_violation)`.
/// - With an empty `run_scope`, always `Err(auth_scope_violation)`.
///
/// For Operator/Observer principals: always `Ok(())` (no run-level restriction).
pub fn check_p080_run_scope(
    principal: &Principal,
    filter_run_id: Option<&str>,
) -> Result<(), &'static str> {
    let restricted = matches!(
        principal.class,
        PrincipalClass::Agent | PrincipalClass::ReadOnlyOperator
    );
    if !restricted {
        return Ok(());
    }
    if let Some(scope) = principal.run_scope.as_ref() {
        if scope.is_empty() {
            // Empty scope list → fail closed: no run is accessible.
            return Err(
                "auth_scope_violation: principal run_scope is empty; no run_id is authorized",
            );
        }
        match filter_run_id {
            Some(id) if scope.iter().any(|s| s == id) => Ok(()),
            _ => Err("auth_scope_violation: filter.run_id is not in the principal's authorized run_scope"),
        }
    } else {
        // Fail-closed: restricted principal with no run_scope cannot access any run's P080 data.
        // Operator must configure run-binding before granting P080 diagnostics access (SEC-P080-001).
        Err("auth_scope_required: restricted principal has no run_scope configured; contact operator to configure run-binding")
    }
}

// ── Principal types ─────────────────────────────────────────────────────

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Principal {
    pub id: String,
    pub class: PrincipalClass,
    #[serde(default)]
    pub tool_capabilities: BTreeSet<CapabilityToolId>,
    #[serde(default)]
    pub resource_capabilities: BTreeSet<ResourceTemplateId>,
    /// P081 v3: explicit caller class override from PrincipalEntry.
    /// None means the class is derived from PrincipalClass per the default rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_class_override: Option<CallerClass>,
    #[serde(default, skip)]
    pub has_explicit_surface_policies: bool,
    #[serde(default, skip)]
    pub graphql_policy: Option<GraphqlPolicy>,
    /// P080 Phase 1: optional server-side run scope for Agent/ReadOnlyOperator principals.
    /// When non-empty, only the listed run_ids are accessible for P080 diagnostics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_scope: Option<Vec<String>>,
}

impl Principal {
    pub fn new(id: impl Into<String>, class: PrincipalClass) -> Self {
        let tool_capabilities = default_tool_capabilities(&class);
        let resource_capabilities = default_resource_capabilities(&class);
        Self {
            id: id.into(),
            class,
            tool_capabilities,
            resource_capabilities,
            caller_class_override: None,
            has_explicit_surface_policies: false,
            graphql_policy: None,
            run_scope: None,
        }
    }

    fn from_entry(entry: &PrincipalEntry) -> Self {
        let mut principal = Principal::new(entry.id.clone(), entry.class.clone());
        principal.caller_class_override = entry.caller_class_override.clone();
        principal.run_scope = entry.run_scope.clone();
        if let Some(policies) = entry.surface_policies.as_ref() {
            principal.has_explicit_surface_policies = true;
            principal.graphql_policy = policies.graphql.clone();
            // surface_policies present: the mcp stanza controls tool access.
            // No mcp stanza means zero MCP tools and zero MCP resources (fail-closed).
            if let Some(mcp) = policies.mcp.as_ref() {
                principal.tool_capabilities = mcp
                    .allowed_tools
                    .iter()
                    .filter_map(|tool| capability_tool_id_for_name(tool))
                    .filter(|id| tool_allowed_for_class(&principal.class, *id))
                    .collect();
                // SEC-HIGH-001: whenever an mcp stanza is present in surface_policies,
                // always zero resource_capabilities regardless of how many tools are
                // granted. Resources are NOT inherited from class defaults; they must be
                // explicitly granted in a separate stanza. This prevents a narrow
                // tool-only Operator principal (e.g. p080.diagnostics.get.v1 only) from
                // accidentally reading run://, artifact://, or report:// resources through
                // the class-default resource matrix.
                principal.resource_capabilities = BTreeSet::new();
            } else {
                // No mcp stanza: fail-closed for both tools and resources.
                principal.tool_capabilities = BTreeSet::new();
                principal.resource_capabilities = BTreeSet::new();
            }
        }
        principal
    }
}

// ── Auth errors ─────────────────────────────────────────────────────────

#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("missing credential")]
    MissingCredential,
    #[error("unknown token")]
    UnknownToken,
    #[error("malformed authorization header")]
    MalformedHeader,
    #[error("principal table load failed: {0}")]
    TableLoadFailed(String),
}

// ── Principal table ─────────────────────────────────────────────────────

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PrincipalEntry {
    token: String,
    id: String,
    class: PrincipalClass,
    /// P072 v2: Per-principal surface policies. Required for app-owned
    /// GraphQL principals in schema_version 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    surface_policies: Option<SurfacePolicies>,
    /// P081 v3: Unix epoch milliseconds after which this principal is no longer valid.
    /// Absent means no expiry (v1/v2 compatibility). Present and in the past → rejected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_at_ms: Option<i64>,
    /// P081 v3: Unix epoch milliseconds before which this principal is not yet valid.
    /// Absent means no not-before constraint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    not_before_ms: Option<i64>,
    /// P081 v3: Explicitly disabled principals are rejected like expired tokens,
    /// with no disclosure of the disable reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    disabled: Option<bool>,
    /// P081 v3: Explicit caller class for automation and developer_break_glass principals.
    /// Absent means the class is derived from PrincipalClass per the default derivation rules.
    /// Only meaningful for schema_version 3 entries; ignored for v1/v2 compatibility principals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    caller_class_override: Option<CallerClass>,
    /// P080 Phase 1: optional server-side run scope for Agent/ReadOnlyOperator principals.
    /// When non-empty, the principal may only access P080 diagnostics for runs whose ID
    /// is in this set; the run_id check is server-derived rather than caller-supplied.
    /// Absent or empty means no explicit scope binding (for Operator class; restricted
    /// classes still require run_id in filter but without membership verification).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_scope: Option<Vec<String>>,
}

/// P072: Per-principal surface policies for schema_version 2.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SurfacePolicies {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphql: Option<GraphqlPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<McpPolicy>,
}

/// P072: GraphQL-specific principal policy.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct GraphqlPolicy {
    #[serde(default)]
    pub allow_queries: bool,
    #[serde(default)]
    pub allow_subscriptions: bool,
    #[serde(default)]
    pub allowed_mutations: Vec<String>,
}

/// P072: MCP-specific principal policy.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct McpPolicy {
    #[serde(default)]
    pub allowed_tools: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PrincipalTableFile {
    #[serde(default)]
    schema_version: Option<u32>,
    principals: Vec<PrincipalEntry>,
}

/// Maximum supported schema version for principal table files.
const MAX_PRINCIPAL_TABLE_SCHEMA_VERSION: u32 = 3;

#[derive(Clone, Debug)]
pub struct PrincipalTable {
    entries: Vec<PrincipalEntry>,
}

#[derive(Clone, Debug)]
pub struct LivePrincipalSource {
    table: Arc<RwLock<PrincipalTable>>,
}

pub type LivePrincipalTable = LivePrincipalSource;

impl LivePrincipalSource {
    pub fn new(table: PrincipalTable) -> Self {
        Self {
            table: Arc::new(RwLock::new(table)),
        }
    }

    pub fn replace(&self, table: PrincipalTable) {
        if let Ok(mut guard) = self.table.write() {
            *guard = table;
        }
    }

    pub fn update(&self, table: PrincipalTable) {
        self.replace(table);
    }

    pub fn mark_unavailable(&self) {
        self.replace(PrincipalTable { entries: vec![] });
    }

    pub fn resolve_bearer(&self, token: &str) -> Result<Principal, AuthError> {
        self.table
            .read()
            .map_err(|_| AuthError::TableLoadFailed("principal table lock poisoned".into()))
            .and_then(|guard| resolve_bearer(token, &guard))
    }

    /// Revalidate an existing stdio/session principal against the live table without
    /// retaining the raw bearer. A missing, disabled, expired, or token-changed entry
    /// fails closed; a re-scoped entry returns the current Principal.
    pub fn resolve_principal_by_id_and_token_fingerprint(
        &self,
        principal_id: &str,
        expected_token_fingerprint: &str,
    ) -> Result<Principal, AuthError> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.table
            .read()
            .map_err(|_| AuthError::TableLoadFailed("principal table lock poisoned".into()))
            .and_then(|guard| {
                guard
                    .entries
                    .iter()
                    .find(|entry| {
                        entry.id == principal_id
                            && is_entry_valid_at(entry, now_ms)
                            && token_fingerprint(&entry.token) == expected_token_fingerprint
                    })
                    .map(Principal::from_entry)
                    .ok_or(AuthError::UnknownToken)
            })
    }
}

fn graphql_policy(
    allow_queries: bool,
    allow_subscriptions: bool,
    allowed_mutations: Vec<String>,
) -> GraphqlPolicy {
    GraphqlPolicy {
        allow_queries,
        allow_subscriptions,
        allowed_mutations,
    }
}

impl PrincipalTable {
    fn single(entry: PrincipalEntry) -> Self {
        Self {
            entries: vec![entry],
        }
    }

    /// Test/fixture stand-in: single operator principal with a known token.
    /// Plain pub fn (not cfg(test)) because integration tests in other crates
    /// need to construct a table without touching the filesystem.
    pub fn test_fixture() -> Self {
        Self::single(PrincipalEntry {
            token: "test-token-xxxxxxxxxxxxxxxxxxxxx".into(),
            id: "test-operator".into(),
            class: PrincipalClass::Operator,
            surface_policies: Some(SurfacePolicies {
                graphql: Some(graphql_policy(true, true, approval_mutations())),
                mcp: None,
            }),
            ..Default::default()
        })
    }

    pub fn test_fixture_with_id(id: impl Into<String>) -> Self {
        let mut table = Self::test_fixture();
        table.entries[0].id = id.into();
        table
    }

    pub fn test_fixture_with_token(token: impl Into<String>) -> Self {
        let mut table = Self::test_fixture();
        table.entries[0].token = token.into();
        table
    }

    pub fn test_fixture_with_class(
        token: impl Into<String>,
        id: impl Into<String>,
        class: PrincipalClass,
    ) -> Self {
        Self::single(PrincipalEntry {
            token: token.into(),
            id: id.into(),
            class,
            ..Default::default()
        })
    }

    pub fn test_fixture_graphql_query_only(
        token: impl Into<String>,
        id: impl Into<String>,
    ) -> Self {
        Self::single(PrincipalEntry {
            token: token.into(),
            id: id.into(),
            class: PrincipalClass::Operator,
            surface_policies: Some(SurfacePolicies {
                graphql: Some(graphql_policy(true, true, vec![])),
                mcp: None,
            }),
            ..Default::default()
        })
    }

    pub fn test_fixture_disabled_token(token: impl Into<String>, id: impl Into<String>) -> Self {
        Self::single(PrincipalEntry {
            token: token.into(),
            id: id.into(),
            class: PrincipalClass::Operator,
            disabled: Some(true),
            ..Default::default()
        })
    }

    /// Observer-class fixture for cross-crate tests that need a non-operator token.
    /// Token length meets the 32-byte minimum required by extract_bearer_token.
    pub fn test_fixture_observer() -> Self {
        Self::test_fixture_with_class(
            "observer-token-xxxxxxxxxxxxxxxxxx",
            "test-observer",
            PrincipalClass::Observer,
        )
    }

    /// P080: ReadOnlyOperator fixture with P080DiagnosticsGet capability and graphql
    /// subscription policy. Used by cross-crate tests for auth_ok_for_p080_subscription.
    pub fn test_fixture_p080_read_only_operator() -> Self {
        Self::single(PrincipalEntry {
            token: "p080-ro-token-xxxxxxxxxxxxxxxxxxxxxxx".into(),
            id: "test-p080-read-only-operator".into(),
            class: PrincipalClass::ReadOnlyOperator,
            surface_policies: Some(SurfacePolicies {
                graphql: Some(graphql_policy(true, true, vec![])),
                mcp: Some(McpPolicy {
                    allowed_tools: vec![
                        "p080.diagnostics.get.v1".into(),
                        "p080.reconcile.request.v1".into(),
                    ],
                }),
            }),
            ..Default::default()
        })
    }

    /// P080: ReadOnlyOperator fixture with a specific run_scope binding.
    /// Used by cross-crate tests to verify run_scope-restricted P080 subscription auth.
    pub fn test_fixture_p080_read_only_operator_with_scope(run_ids: Vec<String>) -> Self {
        let mut table = Self::test_fixture_p080_read_only_operator();
        table.entries[0].run_scope = Some(run_ids);
        table
    }

    /// Read existing principals without ever creating a table or parent directory.
    pub fn load_existing(path: &Path) -> Result<Self, AuthError> {
        Self::load(path, false)
    }

    /// Load from a JSON file. If the file does not exist, bootstrap a default
    /// operator-class principal, write it to disk, and return the table.
    ///
    /// SEC-M002: Relative paths are rejected so a config injection attack cannot
    /// redirect auth to a file resolved against an unpredictable working directory.
    /// Callers in packaged mode should additionally verify canonical containment
    /// against the expected auth root before calling this function.
    pub fn load_or_bootstrap(path: &Path) -> Result<Self, AuthError> {
        Self::load(path, true)
    }

    fn load(path: &Path, allow_bootstrap: bool) -> Result<Self, AuthError> {
        // Reject relative paths unconditionally: principals.json must be an absolute path
        // so the file cannot be redirected by controlling the process working directory.
        if path.is_relative() {
            return Err(AuthError::TableLoadFailed(format!(
                "principals.json path must be absolute; got relative path: {}",
                path.display()
            )));
        }
        if path.exists() {
            // SEC-001: Explicit symlink/mode checks first so error messages are clear,
            // then open with O_NOFOLLOW to atomically close the race window between the
            // metadata check and the read (prevents a symlink swap between the two steps).
            #[cfg(unix)]
            let content = {
                use std::io::Read;
                use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
                let meta = std::fs::symlink_metadata(path).map_err(|e| {
                    AuthError::TableLoadFailed(format!("stat {}: {e}", path.display()))
                })?;
                if meta.file_type().is_symlink() {
                    return Err(AuthError::TableLoadFailed(format!(
                        "principals.json must not be a symlink: {}",
                        path.display()
                    )));
                }
                if meta.nlink() != 1 {
                    return Err(AuthError::TableLoadFailed(format!(
                        "principals.json must not be hard-linked (nlink={}): {}",
                        meta.nlink(),
                        path.display()
                    )));
                }
                if let Some(parent) = path.parent() {
                    let parent_meta = std::fs::symlink_metadata(parent).map_err(|e| {
                        AuthError::TableLoadFailed(format!(
                            "stat auth dir {}: {e}",
                            parent.display()
                        ))
                    })?;
                    let parent_mode = parent_meta.mode() & 0o777;
                    if parent_mode != 0o700 {
                        return Err(AuthError::TableLoadFailed(format!(
                            "principals.json parent directory must have mode 0700, found 0{parent_mode:o}: {}",
                            parent.display()
                        )));
                    }
                }
                let mode = meta.mode() & 0o777;
                if mode != 0o600 {
                    return Err(AuthError::TableLoadFailed(format!(
                        "principals.json must have mode 0600, found 0{mode:o}: {}",
                        path.display()
                    )));
                }
                // O_NOFOLLOW: if a symlink was swapped in between the metadata check
                // above and this open, ELOOP fails the open and the read never happens.
                // O_NOFOLLOW raw values: macOS = 0x100, Linux = 0x20000.
                #[cfg(target_os = "macos")]
                const O_NOFOLLOW: i32 = 0x100;
                #[cfg(not(target_os = "macos"))]
                const O_NOFOLLOW: i32 = 0x20000;
                let mut f = std::fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(O_NOFOLLOW)
                    .open(path)
                    .map_err(|e| {
                        AuthError::TableLoadFailed(format!(
                            "principals.json must not be a symlink (race detected at open): {}: {e}",
                            path.display()
                        ))
                    })?;
                let mut s = String::new();
                f.read_to_string(&mut s).map_err(|e| {
                    AuthError::TableLoadFailed(format!("read {}: {e}", path.display()))
                })?;
                s
            };
            #[cfg(not(unix))]
            let content = std::fs::read_to_string(path)
                .map_err(|e| AuthError::TableLoadFailed(format!("read {}: {e}", path.display())))?;
            let file: PrincipalTableFile = serde_json::from_str(&content).map_err(|e| {
                AuthError::TableLoadFailed(format!("parse {}: {e}", path.display()))
            })?;
            // Accept only documented schema versions fail-closed (Phase 2 contract).
            // Versions 1..=MAX_PRINCIPAL_TABLE_SCHEMA_VERSION are accepted; None is treated
            // as version 1 for backwards compatibility. Version 0 and any unknown value
            // are rejected.
            let effective_version = file.schema_version.unwrap_or(1);
            if effective_version == 0 || effective_version > MAX_PRINCIPAL_TABLE_SCHEMA_VERSION {
                return Err(AuthError::TableLoadFailed(format!(
                    "unsupported schema_version {} in {}: accepted versions are 1..={} (got {})",
                    effective_version,
                    path.display(),
                    MAX_PRINCIPAL_TABLE_SCHEMA_VERSION,
                    effective_version
                )));
            }
            if file.principals.is_empty() {
                return Err(AuthError::TableLoadFailed(
                    "principal table contains zero entries".into(),
                ));
            }
            let principals = normalize_principal_entries(Some(effective_version), file.principals)?;
            // SEC-M-001: validate uniqueness unconditionally for ALL schema versions to prevent
            // order-dependent class resolution in resolve_bearer (last-match-wins with non-short-
            // circuit scan). This check is independent of schema_version.
            validate_no_duplicates(&principals)?;
            if effective_version >= 2 {
                validate_v2_principals(&principals)?;
            }
            // SEC-H-002: schema_version 3 must provide explicit surface_policies for every
            // principal. Entries without surface_policies would fall back to class-default
            // MCP capabilities, bypassing the boundary-aware explicit surface policy model.
            if effective_version >= 3 {
                validate_v3_principals(&principals)?;
            }
            Ok(PrincipalTable {
                entries: principals,
            })
        } else {
            if !allow_bootstrap {
                return Err(AuthError::TableLoadFailed(
                    "existing principal table required".into(),
                ));
            }
            // Bootstrap a default operator token; boundary-aware writers emit schema_version 3.
            // SEC-M-002: use cryptographically random 256-bit token rather than UUID (which has
            // fixed bits and structured format unsuitable for bearer credentials).
            let token = generate_bootstrap_token();
            let entry = default_operator_entry(token.clone());
            let file = PrincipalTableFile {
                schema_version: Some(3),
                principals: vec![entry.clone()],
            };
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    AuthError::TableLoadFailed(format!("create dir {}: {e}", parent.display()))
                })?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
                        .map_err(|e| {
                            AuthError::TableLoadFailed(format!(
                                "chmod auth dir {} to 0700: {e}",
                                parent.display()
                            ))
                        })?;
                }
            }
            let json = serde_json::to_string_pretty(&file)
                .map_err(|e| AuthError::TableLoadFailed(format!("serialize: {e}")))?;
            #[cfg(unix)]
            {
                use std::io::Write;
                use std::os::unix::fs::OpenOptionsExt;
                // O_CREAT|O_EXCL: TOCTOU-safe; fails if a symlink was placed between
                // the path.exists() check and here.
                let mut file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(path)
                    .map_err(|e| {
                        AuthError::TableLoadFailed(format!("create {}: {e}", path.display()))
                    })?;
                file.write_all(json.as_bytes()).map_err(|e| {
                    AuthError::TableLoadFailed(format!("write {}: {e}", path.display()))
                })?;
            }
            #[cfg(not(unix))]
            {
                std::fs::write(path, &json).map_err(|e| {
                    AuthError::TableLoadFailed(format!("write {}: {e}", path.display()))
                })?;
            }
            // Token is written to file only; never emitted to logs or diagnostics.
            tracing::info!(
                path = %path.display(),
                "Auto-bootstrapped default operator principal (token written to file, not logged)"
            );
            Ok(PrincipalTable {
                entries: vec![entry],
            })
        }
    }
}

impl Default for PrincipalEntry {
    fn default() -> Self {
        PrincipalEntry {
            token: String::new(),
            id: String::new(),
            class: PrincipalClass::Operator,
            surface_policies: None,
            expires_at_ms: None,
            not_before_ms: None,
            disabled: None,
            caller_class_override: None,
            run_scope: None,
        }
    }
}

/// Generate a cryptographically random bearer token for bootstrapping.
/// Returns 43-char base64url (without padding) encoding of 32 random bytes = 256 bits entropy.
/// Satisfies P081 token format: 32..4096 visible ASCII, no CTL characters.
fn generate_bootstrap_token() -> String {
    use rand::{rngs::SysRng, TryRng};
    let mut bytes = [0u8; 32];
    let mut rng = SysRng;
    rng.try_fill_bytes(&mut bytes)
        .expect("operating-system random source must be available for bootstrap tokens");
    base64_url_no_pad(&bytes)
}

fn base64_url_no_pad(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((bytes.len() * 4).div_ceil(3));
    for chunk in bytes.chunks(3) {
        let (b0, b1, b2) = (
            chunk[0] as usize,
            *chunk.get(1).unwrap_or(&0) as usize,
            *chunk.get(2).unwrap_or(&0) as usize,
        );
        out.push(ALPHABET[b0 >> 2] as char);
        out.push(ALPHABET[((b0 & 3) << 4) | (b1 >> 4)] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[((b1 & 0xf) << 2) | (b2 >> 6)] as char);
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[b2 & 0x3f] as char);
        }
    }
    out
}

fn default_operator_entry(token: String) -> PrincipalEntry {
    // P083 UI action boundary: the bootstrapped app bearer is limited to approval mutations.
    // P083 lifecycle commands (providerSessionShutdown, p083MarkProviderSessionProcessAbsent,
    // p083RollbackExecution, p083SetEnforcementMode) require an explicitly-configured principal.
    PrincipalEntry {
        token,
        id: "default-operator".into(),
        class: PrincipalClass::Operator,
        surface_policies: Some(SurfacePolicies {
            graphql: Some(GraphqlPolicy {
                allow_queries: true,
                allow_subscriptions: true,
                allowed_mutations: approval_mutations(),
            }),
            mcp: Some(McpPolicy {
                allowed_tools: vec![],
            }),
        }),
        ..Default::default()
    }
}

fn approval_mutations() -> Vec<String> {
    vec!["approveApproval".into(), "rejectApproval".into()]
}

fn p083_lifecycle_mutations() -> Vec<String> {
    vec![
        "providerSessionShutdown".into(),
        "p083MarkProviderSessionProcessAbsent".into(),
        "p083RollbackExecution".into(),
        "p083SetEnforcementMode".into(),
    ]
}

fn operator_full_mutations() -> Vec<String> {
    let mut m = approval_mutations();
    m.extend(p083_lifecycle_mutations());
    m
}

fn is_exact_approval_mutation_set(mutations: &[String]) -> bool {
    let mut sorted = mutations.to_vec();
    sorted.sort();
    sorted == approval_mutations()
}

fn is_full_operator_mutation_set(mutations: &[String]) -> bool {
    let mut sorted = mutations.to_vec();
    sorted.sort();
    let mut expected = operator_full_mutations();
    expected.sort();
    sorted == expected
}

fn normalize_principal_entries(
    schema_version: Option<u32>,
    mut entries: Vec<PrincipalEntry>,
) -> Result<Vec<PrincipalEntry>, AuthError> {
    // v2 and v3 tables are already fully specified; no defaulting is applied.
    // v3 explicitly requires surface_policies on every entry (validated separately),
    // so injecting defaults here would bypass that fail-closed check.
    if schema_version == Some(2) || schema_version == Some(3) {
        return Ok(entries);
    }

    for entry in &mut entries {
        if entry.id == "default-operator"
            && entry.class == PrincipalClass::Operator
            && entry.surface_policies.is_none()
        {
            entry.surface_policies = default_operator_entry(entry.token.clone()).surface_policies;
        }
    }
    Ok(entries)
}

// ── Token resolution ────────────────────────────────────────────────────

/// SEC-H-001: Check whether a principal entry is valid at the given Unix-ms timestamp.
/// Returns false (→ treat as UnknownToken) for expired, not-yet-valid, or disabled entries.
/// Non-disclosing: callers must return UnknownToken regardless of the failure reason.
fn is_entry_valid_at(entry: &PrincipalEntry, now_ms: i64) -> bool {
    entry.disabled != Some(true)
        && entry.expires_at_ms.is_none_or(|exp| now_ms < exp)
        && entry.not_before_ms.is_none_or(|nbf| now_ms >= nbf)
}

pub fn resolve_bearer(token: &str, table: &PrincipalTable) -> Result<Principal, AuthError> {
    use sha2::{Digest, Sha256};
    use subtle::ConstantTimeEq;

    let now_ms = chrono::Utc::now().timestamp_millis();

    // SEC-P081-M004: scan ALL entries without short-circuiting to avoid leaking
    // the position of a matching token through timing. The constant-time comparison
    // prevents leaking whether a match occurred on iteration N vs iteration M.
    // SEC-H-001: only accept entries that are valid at the current time.
    let candidate_hash = Sha256::digest(token.as_bytes());
    let mut found: Option<Principal> = None;
    for entry in &table.entries {
        let stored_hash = Sha256::digest(entry.token.as_bytes());
        if bool::from(stored_hash.ct_eq(&candidate_hash)) && is_entry_valid_at(entry, now_ms) {
            found = Some(Principal::from_entry(entry));
        }
    }
    found.ok_or(AuthError::UnknownToken)
}

/// Non-secret stable fingerprint for comparing a connection credential against
/// a later-reloaded principal table without retaining or exposing the bearer.
pub fn token_fingerprint(token: &str) -> String {
    use sha2::{Digest, Sha256};

    let digest = Sha256::digest(token.as_bytes());
    let mut out = String::with_capacity("sha256:".len() + digest.len() * 2);
    out.push_str("sha256:");
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

pub fn principal_token_fingerprint_by_id(
    table: &PrincipalTable,
    principal_id: &str,
) -> Option<String> {
    table
        .entries
        .iter()
        .find(|entry| entry.id == principal_id)
        .map(|entry| token_fingerprint(&entry.token))
}

/// Extract bearer token from an Authorization header value.
/// Strict grammar: exactly "Bearer <token>" with one SP; no surrounding whitespace.
/// SEC-P081: token length 32..4096 bytes, visible ASCII (0x21-0x7e) only.
pub fn extract_bearer_token(header_value: &str) -> Result<&str, AuthError> {
    let token = header_value
        .strip_prefix("Bearer ")
        .ok_or(AuthError::MalformedHeader)?;
    // SEC-P081: length must be 32..=4096 bytes.
    if token.len() < 32 || token.len() > 4096 {
        return Err(AuthError::MalformedHeader);
    }
    // SEC-P081: all bytes must be visible ASCII (0x21-0x7e, no CTL, no space, no DEL).
    if !token.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(AuthError::MalformedHeader);
    }
    Ok(token)
}

/// ── P081 M-001: unconditional duplicate validation ───────────────────────────

/// Validate that all principal entries have unique ids and unique token values.
/// Applied unconditionally regardless of schema_version to prevent order-dependent
/// class resolution in resolve_bearer (last-match-wins with non-short-circuit scan).
fn validate_no_duplicates(entries: &[PrincipalEntry]) -> Result<(), AuthError> {
    use std::collections::HashSet;
    let (mut ids, mut tokens) = (HashSet::new(), HashSet::new());
    for entry in entries {
        if !ids.insert(&entry.id) {
            return Err(AuthError::TableLoadFailed(format!(
                "duplicate principal id: {}",
                entry.id
            )));
        }
        if !tokens.insert(&entry.token) {
            return Err(AuthError::TableLoadFailed(
                "duplicate token in principal table".into(),
            ));
        }
    }
    Ok(())
}

// ── P072: v2 principal table validation ────────────────────────────────

/// Validate P072 schema_version 2 constraints on app-owned principals.
fn validate_v2_principals(entries: &[PrincipalEntry]) -> Result<(), AuthError> {
    validate_no_duplicates(entries)?;
    let known_mutations = operator_full_mutations();
    for entry in entries {
        if let Some(ref policies) = entry.surface_policies {
            if let Some(ref graphql) = policies.graphql {
                for mutation in &graphql.allowed_mutations {
                    if !known_mutations.contains(mutation) {
                        return Err(AuthError::TableLoadFailed(format!(
                            "unknown mutation '{}' in surface_policies for principal '{}'",
                            mutation, entry.id
                        )));
                    }
                }
            }
            // SEC-P081: validate MCP tool names for ALL principals with MCP surface policies.
            if let Some(ref mcp) = policies.mcp {
                for tool in &mcp.allowed_tools {
                    if capability_tool_id_for_name(tool).is_none() {
                        return Err(AuthError::TableLoadFailed(format!(
                            "unknown MCP tool '{}' in surface_policies for principal '{}'",
                            tool, entry.id
                        )));
                    }
                }
            }
        }
        if matches!(entry.id.as_str(), "default-operator" | "ui_operator") {
            let id = &entry.id;
            let policies = entry.surface_policies.as_ref().ok_or_else(|| {
                AuthError::TableLoadFailed(format!(
                    "{id} must have surface_policies in schema_version 2"
                ))
            })?;
            let graphql = policies.graphql.as_ref().ok_or_else(|| {
                AuthError::TableLoadFailed(format!("{id} must have graphql surface_policies"))
            })?;
            if id == "ui_operator" && !is_exact_approval_mutation_set(&graphql.allowed_mutations) {
                return Err(AuthError::TableLoadFailed(
                    "ui_operator must allow exactly approveApproval and rejectApproval".into(),
                ));
            }
            if !graphql.allow_queries || !graphql.allow_subscriptions {
                return Err(AuthError::TableLoadFailed(format!(
                    "{id} must allow GraphQL queries and subscriptions"
                )));
            }
            if id == "default-operator"
                && !is_exact_approval_mutation_set(&graphql.allowed_mutations)
                && !is_full_operator_mutation_set(&graphql.allowed_mutations)
            {
                return Err(AuthError::TableLoadFailed(
                    "default-operator must allow either the approval mutation set or the full operator lifecycle mutation set".into(),
                ));
            }
            if id == "ui_operator"
                && policies
                    .mcp
                    .as_ref()
                    .is_some_and(|mcp| !mcp.allowed_tools.is_empty())
            {
                return Err(AuthError::TableLoadFailed(
                    "ui_operator must not allow MCP tools".into(),
                ));
            }
        }
    }
    Ok(())
}

/// SEC-H-002: Validate that every schema_version 3 principal has explicit surface_policies.
/// A v3 principal without surface_policies would silently fall back to broad class-default
/// capabilities, bypassing the boundary-aware policy model.
fn validate_v3_principals(entries: &[PrincipalEntry]) -> Result<(), AuthError> {
    for entry in entries {
        if entry.surface_policies.is_none() {
            return Err(AuthError::TableLoadFailed(format!(
                "schema_version 3 principal '{}' (class {:?}) must have explicit surface_policies; \
                 principals without explicit transport policies are rejected in v3 to prevent \
                 unintended class-default capability inheritance",
                entry.id, entry.class
            )));
        }
    }
    Ok(())
}

/// P081: Derive a diagnostic-only token identifier for audit log correlation.
///
/// Computes `base32(sha256("p081-v1-token-id" || principal_id || token))[0..26]`
/// per the P081 security hardening contract — a 26-character RFC 4648 base32 string.
/// The salt and principal_id prevent precomputation and ensure different principals
/// with the same token produce distinct token_ids.
/// This is v1 compatibility only; the raw token is never stored or returned.
/// SEC-P081-M002: derived token_id stays in-process; never written to logs or wire.
pub fn derive_token_id(token: &str, principal_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"p081-v1-token-id");
    h.update(principal_id.as_bytes());
    h.update(token.as_bytes());
    let hash = h.finalize();
    base32_encode_truncated(&hash, 26)
}

/// RFC 4648 base32 encoding (uppercase A-Z, 2-7), truncated to `len` characters.
fn base32_encode_truncated(bytes: &[u8], len: usize) -> String {
    const ALPHA: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::with_capacity(len);
    let mut bits: u32 = 0;
    let mut bit_count: u32 = 0;
    for &byte in bytes {
        bits = (bits << 8) | (byte as u32);
        bit_count += 8;
        while bit_count >= 5 {
            bit_count -= 5;
            out.push(ALPHA[((bits >> bit_count) & 0x1F) as usize] as char);
            if out.len() == len {
                return out;
            }
        }
    }
    if out.len() < len && bit_count > 0 {
        out.push(ALPHA[((bits << (5 - bit_count)) & 0x1F) as usize] as char);
    }
    out
}

/// P081 Phase 2: Resolve the CallerClass for a bearer token.
/// Returns None if the token is not found or the entry is expired/disabled.
pub fn resolve_caller_class_for_token(table: &PrincipalTable, token: &str) -> Option<CallerClass> {
    resolve_bearer(token, table)
        .ok()
        .map(|p| derive_caller_class(&p))
}

/// P072: Look up a principal by exact id.
pub fn find_principal_by_id(table: &PrincipalTable, id: &str) -> Option<Principal> {
    table
        .entries
        .iter()
        .find(|e| e.id == id)
        .map(Principal::from_entry)
}

fn entry_graphql_policy<'a>(
    table: &'a PrincipalTable,
    principal_id: &str,
) -> Option<&'a GraphqlPolicy> {
    table
        .entries
        .iter()
        .find(|e| e.id == principal_id)?
        .surface_policies
        .as_ref()?
        .graphql
        .as_ref()
}

fn check_principal_graphql_policy(
    principal: &Principal,
    check: impl FnOnce(&GraphqlPolicy) -> bool,
) -> Option<bool> {
    principal
        .has_explicit_surface_policies
        .then(|| principal.graphql_policy.as_ref().is_some_and(check))
}

/// P072: Check if a mutation is allowed for a principal based on v2 surface_policies.
/// Returns None if the principal has no surface_policies (v1 behavior applies).
pub fn is_mutation_allowed_by_principal_surface_policy(
    principal: &Principal,
    mutation_name: &str,
) -> Option<bool> {
    check_principal_graphql_policy(principal, |g| {
        g.allowed_mutations.iter().any(|m| m == mutation_name)
    })
}

pub fn is_mutation_allowed_by_surface_policy(
    table: &PrincipalTable,
    principal_id: &str,
    mutation_name: &str,
) -> Option<bool> {
    entry_graphql_policy(table, principal_id)
        .map(|g| g.allowed_mutations.iter().any(|m| m == mutation_name))
}

/// P072: Check if GraphQL queries are allowed for a principal based on v2 surface_policies.
pub fn is_query_allowed_by_principal_surface_policy(principal: &Principal) -> Option<bool> {
    check_principal_graphql_policy(principal, |g| g.allow_queries)
}

pub fn is_query_allowed_by_surface_policy(
    table: &PrincipalTable,
    principal_id: &str,
) -> Option<bool> {
    entry_graphql_policy(table, principal_id).map(|g| g.allow_queries)
}

/// P072: Check if GraphQL subscriptions are allowed for a principal based on v2 surface_policies.
pub fn is_subscription_allowed_by_principal_surface_policy(principal: &Principal) -> Option<bool> {
    check_principal_graphql_policy(principal, |g| g.allow_subscriptions)
}

pub fn is_subscription_allowed_by_surface_policy(
    table: &PrincipalTable,
    principal_id: &str,
) -> Option<bool> {
    entry_graphql_policy(table, principal_id).map(|g| g.allow_subscriptions)
}

// ── Capability filtering ────────────────────────────────────────────────

/// Dedicated Xcode administration boundary; a class label alone is insufficient.
pub fn require_xcode_operator(
    principal: &Principal,
    capability: CapabilityToolId,
    run_id: Option<uuid::Uuid>,
) -> Result<(), &'static str> {
    if principal.class != PrincipalClass::Operator
        || !matches!(
            capability,
            CapabilityToolId::XcodeEffectsDiagnostics
                | CapabilityToolId::XcodeEffectsReconcile
                | CapabilityToolId::XcodeProjectTrust
        )
        || !principal.tool_capabilities.contains(&capability)
    {
        return Err("xcode_operator_required");
    }
    if run_id.is_some_and(|id| id.is_nil()) {
        return Err("xcode_operator_run_scope_required");
    }
    let unrestricted = !principal.has_explicit_surface_policies
        && principal.graphql_policy.is_none()
        && principal.caller_class_override.is_none()
        && principal.run_scope.is_none()
        && principal.tool_capabilities == default_tool_capabilities(&PrincipalClass::Operator)
        && principal.resource_capabilities
            == default_resource_capabilities(&PrincipalClass::Operator);
    if unrestricted {
        return Ok(());
    }
    if !principal.has_explicit_surface_policies {
        return Err("xcode_operator_explicit_capability_required");
    }
    let explicitly_global = principal.run_scope.is_none()
        && principal
            .tool_capabilities
            .contains(&CapabilityToolId::XcodeGlobalAdmin);
    // Trust records are shared by every run using the same root/project. A
    // run-scoped caller must never mutate them, even for its own valid run.
    if capability == CapabilityToolId::XcodeProjectTrust {
        return if explicitly_global {
            Ok(())
        } else {
            Err("xcode_operator_global_scope_required")
        };
    }
    let run = run_id
        .ok_or("xcode_operator_run_scope_required")?
        .to_string();
    if explicitly_global
        || principal
            .run_scope
            .as_ref()
            .is_some_and(|scope| scope.contains(&run))
    {
        Ok(())
    } else {
        Err("xcode_operator_run_scope_required")
    }
}

#[cfg(test)]
mod xcode_operator_tests {
    use super::*;

    fn loaded_v3_operator(tools: &[&str], scope: Option<Vec<String>>) -> Principal {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.path().join("principals.json");
        let token = "fixture-xcode-global-operator-token";
        let record = serde_json::json!({"schema_version": 3, "principals": [{
            "id": "explicit-xcode-operator", "class": "operator", "token": token,
            "surface_policies": {"mcp": {"allowed_tools": tools}}, "run_scope": scope
        }]});
        std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let table = PrincipalTable::load_or_bootstrap(&path).unwrap();
        resolve_bearer(token, &table).unwrap()
    }

    #[test]
    fn loaded_v3_explicit_global_xcode_admin_can_authorize_bootstrap() {
        let principal = loaded_v3_operator(&["xcode.global_admin", "xcode.project_trust"], None);
        assert!(principal.has_explicit_surface_policies);
        assert!(principal
            .tool_capabilities
            .contains(&CapabilityToolId::XcodeGlobalAdmin));
        require_xcode_operator(&principal, CapabilityToolId::XcodeProjectTrust, None).unwrap();
        require_xcode_operator(
            &principal,
            CapabilityToolId::XcodeProjectTrust,
            Some(uuid::Uuid::new_v4()),
        )
        .unwrap();
        let marker_only = loaded_v3_operator(&["xcode.global_admin"], None);
        assert!(
            require_xcode_operator(&marker_only, CapabilityToolId::XcodeProjectTrust, None)
                .is_err()
        );
        let specific_only = loaded_v3_operator(&["xcode.project_trust"], None);
        assert!(
            require_xcode_operator(&specific_only, CapabilityToolId::XcodeProjectTrust, None)
                .is_err()
        );
        assert!(!Principal::new("legacy", PrincipalClass::Operator)
            .tool_capabilities
            .contains(&CapabilityToolId::XcodeGlobalAdmin));
        let ui = Principal::from_entry(&default_operator_entry("fixture-ui-token".into()));
        assert!(!ui
            .tool_capabilities
            .contains(&CapabilityToolId::XcodeGlobalAdmin));
        assert!(require_xcode_operator(&ui, CapabilityToolId::XcodeProjectTrust, None).is_err());
    }

    #[test]
    fn loaded_v3_run_scoped_operator_cannot_mutate_global_project_trust() {
        let run = uuid::Uuid::new_v4();
        for tools in [
            vec!["xcode.project_trust"],
            vec!["xcode.global_admin", "xcode.project_trust"],
        ] {
            let principal = loaded_v3_operator(&tools, Some(vec![run.to_string()]));
            assert!(require_xcode_operator(
                &principal,
                CapabilityToolId::XcodeProjectTrust,
                Some(run)
            )
            .is_err());
            assert!(
                require_xcode_operator(&principal, CapabilityToolId::XcodeProjectTrust, None)
                    .is_err()
            );
        }
        let diagnostic = loaded_v3_operator(&["xcode.effects.get"], Some(vec![run.to_string()]));
        require_xcode_operator(
            &diagnostic,
            CapabilityToolId::XcodeEffectsDiagnostics,
            Some(run),
        )
        .unwrap();
        assert!(require_xcode_operator(
            &diagnostic,
            CapabilityToolId::XcodeEffectsDiagnostics,
            None
        )
        .is_err());
    }

    #[test]
    fn full_operator_has_distinct_xcode_administration_capabilities() {
        let operator = Principal::new("operator", PrincipalClass::Operator);
        for capability in [
            CapabilityToolId::XcodeEffectsDiagnostics,
            CapabilityToolId::XcodeEffectsReconcile,
            CapabilityToolId::XcodeProjectTrust,
        ] {
            require_xcode_operator(&operator, capability, None).unwrap();
        }
        assert!(is_tool_allowed(&operator, "xcode.effects.list"));
        assert!(is_tool_allowed(&operator, "xcode.effects.get"));
        assert!(is_tool_allowed(&operator, "xcode.effects.reconcile"));
        assert!(is_tool_allowed(&operator, "xcode.project_trust"));
    }

    #[test]
    fn restricted_operator_requires_specific_capability_and_explicit_matching_run() {
        let run = uuid::Uuid::new_v4();
        let mut operator = Principal::new("restricted", PrincipalClass::Operator);
        operator.has_explicit_surface_policies = true;
        operator.tool_capabilities = BTreeSet::from([CapabilityToolId::XcodeEffectsDiagnostics]);
        assert!(require_xcode_operator(
            &operator,
            CapabilityToolId::XcodeEffectsDiagnostics,
            Some(run)
        )
        .is_err());
        operator.run_scope = Some(vec![run.to_string()]);
        require_xcode_operator(
            &operator,
            CapabilityToolId::XcodeEffectsDiagnostics,
            Some(run),
        )
        .unwrap();
        assert!(
            require_xcode_operator(&operator, CapabilityToolId::XcodeEffectsDiagnostics, None)
                .is_err()
        );
        assert!(require_xcode_operator(
            &operator,
            CapabilityToolId::XcodeEffectsDiagnostics,
            Some(uuid::Uuid::new_v4())
        )
        .is_err());
        assert!(require_xcode_operator(
            &operator,
            CapabilityToolId::XcodeEffectsReconcile,
            Some(run)
        )
        .is_err());
        assert!(
            require_xcode_operator(&operator, CapabilityToolId::XcodeProjectTrust, Some(run))
                .is_err()
        );
    }

    #[test]
    fn non_operator_cannot_gain_xcode_administration_from_capability_bits() {
        for class in [
            PrincipalClass::Agent,
            PrincipalClass::Observer,
            PrincipalClass::ReadOnlyOperator,
        ] {
            let run = uuid::Uuid::new_v4();
            let mut principal = Principal::new("not-operator", class);
            principal.run_scope = Some(vec![run.to_string()]);
            principal
                .tool_capabilities
                .insert(CapabilityToolId::XcodeEffectsReconcile);
            assert!(require_xcode_operator(
                &principal,
                CapabilityToolId::XcodeEffectsReconcile,
                Some(run)
            )
            .is_err());
            assert!(!is_tool_allowed(&principal, "xcode.effects.reconcile"));
        }
    }

    #[test]
    fn run_scope_alone_does_not_implicitly_grant_operator_admin_capabilities() {
        let run = uuid::Uuid::new_v4();
        let mut principal = Principal::new("scoped-only", PrincipalClass::Operator);
        principal.run_scope = Some(vec![run.to_string()]);
        for capability in [
            CapabilityToolId::XcodeEffectsDiagnostics,
            CapabilityToolId::XcodeEffectsReconcile,
            CapabilityToolId::XcodeProjectTrust,
        ] {
            assert!(require_xcode_operator(&principal, capability, Some(run)).is_err());
        }
    }
}

fn is_p039_mutation(id: CapabilityToolId) -> bool {
    matches!(
        id,
        CapabilityToolId::RunsContinueBlocked
            | CapabilityToolId::RunsContinuationActivate
            | CapabilityToolId::RunsContinuationReconcile
            | CapabilityToolId::RunsContinuationAbort
    )
}

fn is_p039_capability(id: CapabilityToolId) -> bool {
    is_p039_mutation(id)
        || matches!(
            id,
            CapabilityToolId::RunsContinuationPreview | CapabilityToolId::RunsContinuationGet
        )
}

/// P039 mutation eligibility for an already freshly authenticated principal.
/// Call on every request/replay; a cached Principal cannot prove non-revocation.
/// BoundaryPolicy and canonical source admission remain service responsibilities.
/// MCP Operators normally derive AgentOperator; that is not a provider Agent.
pub fn require_p039_mutation(
    principal: &Principal,
    capability: CapabilityToolId,
) -> Result<(), &'static str> {
    if !is_p039_mutation(capability)
        || principal.class != PrincipalClass::Operator
        || principal.run_scope.is_some()
        || !principal.tool_capabilities.contains(&capability)
        || !matches!(
            derive_caller_class_for_mcp(principal),
            CallerClass::UiOperator | CallerClass::AgentOperator
        )
    {
        return Err("p039_mutation_not_authorized");
    }
    Ok(())
}

pub fn filter_tools(principal: &Principal, ids: &[CapabilityToolId]) -> Vec<CapabilityToolId> {
    ids.iter()
        .copied()
        .filter(|id| {
            tool_allowed_for_class(&principal.class, *id)
                && principal.tool_capabilities.contains(id)
                && (!is_p039_mutation(*id) || require_p039_mutation(principal, *id).is_ok())
        })
        .collect()
}

pub fn filter_resources(
    principal: &Principal,
    ids: &[ResourceTemplateId],
) -> Vec<ResourceTemplateId> {
    ids.iter()
        .copied()
        .filter(|id| {
            resource_allowed_for_class(&principal.class, *id)
                && principal.resource_capabilities.contains(id)
        })
        .collect()
}

/// Check if a specific tool is allowed for a principal.
pub fn is_tool_allowed(principal: &Principal, tool_name: &str) -> bool {
    let Some(id) = capability_tool_id_for_name(tool_name) else {
        return false;
    };
    filter_tools(principal, &[id]).len() == 1
}

fn default_tool_capabilities(class: &PrincipalClass) -> BTreeSet<CapabilityToolId> {
    all_tool_capabilities()
        .into_iter()
        .filter(|id| {
            !matches!(
                id,
                CapabilityToolId::XcodeGlobalAdmin | CapabilityToolId::P114RolloutManage
            ) && !is_p039_capability(*id)
                && tool_allowed_for_class(class, *id)
        })
        .collect()
}

fn all_tool_capabilities() -> [CapabilityToolId; 76] {
    [
        CapabilityToolId::IdeasCreate,
        CapabilityToolId::IdeasList,
        CapabilityToolId::RunsStart,
        CapabilityToolId::RunsList,
        CapabilityToolId::RunsGet,
        CapabilityToolId::RunsContinuationPreview,
        CapabilityToolId::RunsContinueBlocked,
        CapabilityToolId::RunsContinuationGet,
        CapabilityToolId::RunsContinuationActivate,
        CapabilityToolId::RunsContinuationReconcile,
        CapabilityToolId::RunsContinuationAbort,
        CapabilityToolId::RunsMainSyncRequest,
        CapabilityToolId::RunsMainSyncRetry,
        CapabilityToolId::RunsMainSyncSetOverride,
        CapabilityToolId::RunsMainSyncRepairState,
        CapabilityToolId::RunsMainSyncRecordRecoveryDecision,
        CapabilityToolId::RunsKnowledgeCapsuleIgnore,
        CapabilityToolId::RunsRetrofitCatalogSnapshot,
        CapabilityToolId::RunsCancel,
        CapabilityToolId::RunsResumeEscalationDeadline,
        CapabilityToolId::RunsResumeEscalationChain,
        CapabilityToolId::ApprovalsList,
        CapabilityToolId::ApprovalsResolve,
        CapabilityToolId::StagesRetry,
        CapabilityToolId::StagesConsumeProviderQuotaHold,
        CapabilityToolId::WorkflowConflictsResolve,
        CapabilityToolId::WorkflowLoopBudgetExtend,
        CapabilityToolId::LegacyDiscoveryOverrideCreate,
        CapabilityToolId::ReportsGet,
        CapabilityToolId::ArtifactsOverrideContract,
        CapabilityToolId::WorkflowOutputsSubmit,
        CapabilityToolId::ReviewEvidenceRead,
        CapabilityToolId::ReviewContextGet,
        CapabilityToolId::ReviewSourceAccessConfigure,
        CapabilityToolId::ReviewContextAdmissionConfigure,
        CapabilityToolId::ReviewHistorySearch,
        CapabilityToolId::ReviewStorageRead,
        CapabilityToolId::ReviewStorageManage,
        CapabilityToolId::P114RolloutManage,
        CapabilityToolId::StewardRunAnalysis,
        CapabilityToolId::StewardListAnalyses,
        CapabilityToolId::StewardGetAnalysis,
        CapabilityToolId::StorageHealth,
        CapabilityToolId::RuntimeHealth,
        CapabilityToolId::OperatorAlertsList,
        CapabilityToolId::StorageWritePressure,
        CapabilityToolId::StorageEvidenceSpoolSummary,
        CapabilityToolId::StorageReconcileEvidenceOrphans,
        CapabilityToolId::ProposalGateSettle,
        // P078: durable side-effect ledger tools (Operator-only).
        CapabilityToolId::EffectsList,
        CapabilityToolId::EffectsInspect,
        CapabilityToolId::EffectsReconcile,
        CapabilityToolId::EffectsMarkConflict,
        CapabilityToolId::EffectsMarkUnrecoverable,
        CapabilityToolId::EffectsClearAfterManualVerification,
        // P087: storage admin tools (Operator-only).
        CapabilityToolId::StorageMaintenanceRepairSlot,
        CapabilityToolId::StorageProjectionsClearBacklog,
        CapabilityToolId::StorageProjectionsClearPoison,
        CapabilityToolId::AgentsContinuationStatus,
        CapabilityToolId::AgentsContinuationCandidates,
        CapabilityToolId::AgentsContinueWork,
        CapabilityToolId::AutomationAutoRetryLatest,
        CapabilityToolId::P080DiagnosticsGet,
        CapabilityToolId::P080ReconcileRequest,
        CapabilityToolId::P080ClearPermanentHold,
        // P083: provider session and enforcement mode lifecycle tools (Operator-only).
        CapabilityToolId::ProviderSessionShutdown,
        CapabilityToolId::ProviderSessionMarkProcessAbsent,
        CapabilityToolId::P083RollbackExecution,
        CapabilityToolId::P083SetEnforcementMode,
        CapabilityToolId::RetryRun,
        CapabilityToolId::SideEffectsForceReconcile,
        // P089: read-only advisory temporary artifact inventory preview.
        CapabilityToolId::TempArtifactsInventoryPreview,
        CapabilityToolId::XcodeEffectsDiagnostics,
        CapabilityToolId::XcodeEffectsReconcile,
        CapabilityToolId::XcodeProjectTrust,
        CapabilityToolId::XcodeGlobalAdmin,
    ]
}

fn tool_allowed_for_class(class: &PrincipalClass, id: CapabilityToolId) -> bool {
    use CapabilityToolId as T;
    use PrincipalClass as C;
    match id {
        T::RunsContinuationPreview | T::RunsContinuationGet => {
            matches!(
                class,
                C::Operator | C::ReadOnlyOperator | C::Agent | C::Observer
            )
        }
        // SEC-P080-001: ReadOnlyOperator is scoped to P080 diagnostic tools only.
        T::ReviewHistorySearch
        | T::ReviewEvidenceRead
        | T::ReviewContextGet
        | T::IdeasList
        | T::RunsList
        | T::RunsGet => matches!(class, C::Operator | C::Agent | C::Observer),
        T::IdeasCreate | T::AgentsContinueWork => matches!(class, C::Operator | C::Agent),
        T::ApprovalsList
        | T::StewardListAnalyses
        | T::StewardGetAnalysis
        | T::AgentsContinuationStatus
        | T::AgentsContinuationCandidates
        | T::AutomationAutoRetryLatest => matches!(class, C::Operator | C::Observer),
        // P080: diagnostics.get and reconcile.request (diagnose_only) are allowed for ReadOnlyOperator.
        T::P080DiagnosticsGet | T::P080ReconcileRequest => {
            matches!(class, C::Operator | C::ReadOnlyOperator)
        }
        // Exhaustive Operator-only capability set (no wildcard so new variants must be classified).
        T::RunsContinueBlocked
        | T::RunsContinuationActivate
        | T::RunsContinuationReconcile
        | T::RunsContinuationAbort
        | T::ReviewStorageRead
        | T::ReviewStorageManage
        | T::P114RolloutManage
        | T::ReviewSourceAccessConfigure
        | T::ReviewContextAdmissionConfigure
        | T::WorkflowOutputsSubmit
        | T::XcodeEffectsDiagnostics
        | T::XcodeEffectsReconcile
        | T::XcodeProjectTrust
        | T::XcodeGlobalAdmin
        | T::RunsStart
        | T::RunsMainSyncRequest
        | T::RunsMainSyncRetry
        | T::RunsMainSyncSetOverride
        | T::RunsMainSyncRepairState
        | T::RunsMainSyncRecordRecoveryDecision
        | T::RunsKnowledgeCapsuleIgnore
        | T::RunsRetrofitCatalogSnapshot
        | T::RunsCancel
        | T::RunsResumeEscalationDeadline
        | T::RunsResumeEscalationChain
        | T::ApprovalsResolve
        | T::StagesRetry
        | T::StagesConsumeProviderQuotaHold
        | T::WorkflowConflictsResolve
        | T::WorkflowLoopBudgetExtend
        | T::LegacyDiscoveryOverrideCreate
        | T::ReportsGet
        | T::ArtifactsOverrideContract
        | T::StewardRunAnalysis
        | T::StorageHealth
        | T::RuntimeHealth
        | T::OperatorAlertsList
        | T::StorageWritePressure
        | T::StorageEvidenceSpoolSummary
        | T::StorageReconcileEvidenceOrphans
        | T::ProposalGateSettle
        | T::EffectsList
        | T::EffectsInspect
        | T::EffectsReconcile
        | T::EffectsMarkConflict
        | T::EffectsMarkUnrecoverable
        | T::EffectsClearAfterManualVerification
        | T::StorageMaintenanceRepairSlot
        | T::StorageProjectionsClearBacklog
        | T::StorageProjectionsClearPoison
        | T::P080ClearPermanentHold
        | T::ProviderSessionShutdown
        | T::ProviderSessionMarkProcessAbsent
        | T::P083RollbackExecution
        | T::P083SetEnforcementMode
        | T::RetryRun
        | T::SideEffectsForceReconcile
        | T::TempArtifactsInventoryPreview => matches!(class, C::Operator),
    }
}

// ── Resource capability filtering ───────────────────────────────────────

fn default_resource_capabilities(class: &PrincipalClass) -> BTreeSet<ResourceTemplateId> {
    all_resource_templates()
        .into_iter()
        .filter(|id| resource_allowed_for_class(class, *id))
        .collect()
}

pub fn all_resource_templates() -> [ResourceTemplateId; 12] {
    use ResourceTemplateId as R;
    [
        R::RunEntity,
        R::IdeaEntity,
        R::ArtifactEntity,
        R::ReportEntity,
        R::StewardAnalysisEntity,
        R::ChainworksRuns,
        R::ChainworksIdeas,
        R::ChainworksApprovalsInbox,
        R::ChainworksRunStages,
        R::ChainworksRunArtifacts,
        R::ChainworksWorkflowOutput,
        R::ChainworksRunTempArtifactInventory,
    ]
}

pub fn is_resource_allowed(principal: &Principal, id: ResourceTemplateId) -> bool {
    resource_allowed_for_class(&principal.class, id)
        && principal.resource_capabilities.contains(&id)
}

fn resource_allowed_for_class(class: &PrincipalClass, id: ResourceTemplateId) -> bool {
    use PrincipalClass as C;
    use ResourceTemplateId as R;
    // SEC-P080-001: ReadOnlyOperator has no default MCP resource capabilities.
    if matches!(class, C::ReadOnlyOperator) {
        return false;
    }
    match id {
        R::RunEntity | R::IdeaEntity | R::ChainworksRuns | R::ChainworksIdeas => true,
        // SEC-HIGH-001: sensitive operator payloads restricted to Operator only.
        R::ArtifactEntity
        | R::ReportEntity
        | R::ChainworksWorkflowOutput
        | R::ChainworksRunTempArtifactInventory => matches!(class, C::Operator),
        R::StewardAnalysisEntity
        | R::ChainworksApprovalsInbox
        | R::ChainworksRunStages
        | R::ChainworksRunArtifacts => matches!(class, C::Operator | C::Observer),
    }
}

pub fn match_resource_uri<F>(
    principal: &Principal,
    uri: &str,
    classify_uri: F,
) -> Option<ResourceTemplateId>
where
    F: FnOnce(&str) -> Option<ResourceTemplateId>,
{
    let id = classify_uri(uri)?;
    is_resource_allowed(principal, id).then_some(id)
}

fn capability_tool_id_for_name(name: &str) -> Option<CapabilityToolId> {
    match name {
        "review_history.list.v1" => Some(CapabilityToolId::ReviewContextGet),
        "review_history.search.v1" => Some(CapabilityToolId::ReviewHistorySearch),
        "p114.rollout.manage.v1" => Some(CapabilityToolId::P114RolloutManage),
        "review_storage.get.v1" => Some(CapabilityToolId::ReviewStorageRead),
        "review_storage.route.v1" | "review_storage.backup.v1" | "review_storage.backup.cancel.v1" | "review_storage.archive.v1" | "review_storage.restore.v1" | "review_storage.admission.get.v1" | "review_storage.admission.attest.v1" | "review_storage.admission.disable.v1" => Some(CapabilityToolId::ReviewStorageManage),
        "review_evidence.read.v1" => Some(CapabilityToolId::ReviewEvidenceRead),
        "review_context.get.v1" => Some(CapabilityToolId::ReviewContextGet),
        "review_context.admission.get.v1"
        | "review_context.admission.attest.v1"
        | "review_context.admission.enable.v1"
        | "review_context.admission.disable.v1" => {
            Some(CapabilityToolId::ReviewContextAdmissionConfigure)
        }
        "review_source_access.configure.v1" => Some(CapabilityToolId::ReviewSourceAccessConfigure),
        "workflow_outputs.submit" | "workflow_outputs.amend_draft.v1" => {
            Some(CapabilityToolId::WorkflowOutputsSubmit)
        }
        "xcode.effects.list" | "xcode.effects.get" => {
            Some(CapabilityToolId::XcodeEffectsDiagnostics)
        }
        "xcode.effects.reconcile" => Some(CapabilityToolId::XcodeEffectsReconcile),
        "xcode.project_trust" => Some(CapabilityToolId::XcodeProjectTrust),
        "xcode.global_admin" => Some(CapabilityToolId::XcodeGlobalAdmin),
        "ideas.create" => Some(CapabilityToolId::IdeasCreate),
        "ideas.list" => Some(CapabilityToolId::IdeasList),
        "runs.start" => Some(CapabilityToolId::RunsStart),
        "runs.list" => Some(CapabilityToolId::RunsList),
        "runs.get" => Some(CapabilityToolId::RunsGet),
        "runs.continuation_preview" => Some(CapabilityToolId::RunsContinuationPreview),
        "runs.continue_blocked" => Some(CapabilityToolId::RunsContinueBlocked),
        "runs.continuation_get" => Some(CapabilityToolId::RunsContinuationGet),
        "runs.continuation_activate" => Some(CapabilityToolId::RunsContinuationActivate),
        "runs.continuation_reconcile" => Some(CapabilityToolId::RunsContinuationReconcile),
        "runs.continuation_abort" => Some(CapabilityToolId::RunsContinuationAbort),
        "runs.main_sync.request" => Some(CapabilityToolId::RunsMainSyncRequest),
        "runs.main_sync.retry" => Some(CapabilityToolId::RunsMainSyncRetry),
        "runs.main_sync.set_override" => Some(CapabilityToolId::RunsMainSyncSetOverride),
        "runs.main_sync.repair_state" => Some(CapabilityToolId::RunsMainSyncRepairState),
        "runs.main_sync.record_recovery_decision" => {
            Some(CapabilityToolId::RunsMainSyncRecordRecoveryDecision)
        }
        "runs.knowledge_capsule.ignore" => Some(CapabilityToolId::RunsKnowledgeCapsuleIgnore),
        "runs.retrofit_catalog_snapshot" => Some(CapabilityToolId::RunsRetrofitCatalogSnapshot),
        "runs.cancel" => Some(CapabilityToolId::RunsCancel),
        "runs.resume_escalation_deadline" => Some(CapabilityToolId::RunsResumeEscalationDeadline),
        "runs.resume_escalation_chain" => Some(CapabilityToolId::RunsResumeEscalationChain),
        "approvals.list" => Some(CapabilityToolId::ApprovalsList),
        "approvals.resolve" => Some(CapabilityToolId::ApprovalsResolve),
        "stages.retry" => Some(CapabilityToolId::StagesRetry),
        "stages.consume_provider_quota_hold" => {
            Some(CapabilityToolId::StagesConsumeProviderQuotaHold)
        }
        "workflow_conflicts.resolve" => Some(CapabilityToolId::WorkflowConflictsResolve),
        "workflow_loop_budget.extend" => Some(CapabilityToolId::WorkflowLoopBudgetExtend),
        "legacy_discovery_override_create" => Some(CapabilityToolId::LegacyDiscoveryOverrideCreate),
        "reports.get" => Some(CapabilityToolId::ReportsGet),
        "artifacts.override_contract" => Some(CapabilityToolId::ArtifactsOverrideContract),
        "steward.run_analysis" => Some(CapabilityToolId::StewardRunAnalysis),
        "steward.list_analyses" => Some(CapabilityToolId::StewardListAnalyses),
        "steward.get_analysis" => Some(CapabilityToolId::StewardGetAnalysis),
        "storage.health" => Some(CapabilityToolId::StorageHealth),
        "runtime.health" | "boundary.runtime.get" => Some(CapabilityToolId::RuntimeHealth),
        "storage.write_pressure" => Some(CapabilityToolId::StorageWritePressure),
        "storage.evidence_spool_summary" => Some(CapabilityToolId::StorageEvidenceSpoolSummary),
        "storage.reconcile_evidence_orphans" => {
            Some(CapabilityToolId::StorageReconcileEvidenceOrphans)
        }
        "runs.settle_proposal_gate" => Some(CapabilityToolId::ProposalGateSettle),
        // P078: durable side-effect ledger tools.
        "effects.list" => Some(CapabilityToolId::EffectsList),
        "effects.inspect" => Some(CapabilityToolId::EffectsInspect),
        "effects.reconcile" => Some(CapabilityToolId::EffectsReconcile),
        "effects.mark_conflict" => Some(CapabilityToolId::EffectsMarkConflict),
        "effects.mark_unrecoverable" => Some(CapabilityToolId::EffectsMarkUnrecoverable),
        "effects.clear_after_manual_verification" => {
            Some(CapabilityToolId::EffectsClearAfterManualVerification)
        }
        "storage.maintenance.repair_slot" => Some(CapabilityToolId::StorageMaintenanceRepairSlot),
        "storage.projections.clear_backlog" => {
            Some(CapabilityToolId::StorageProjectionsClearBacklog)
        }
        "storage.projections.clear_poison" => Some(CapabilityToolId::StorageProjectionsClearPoison),
        "agents.continuation_status" => Some(CapabilityToolId::AgentsContinuationStatus),
        "agents.continuation_candidates" => Some(CapabilityToolId::AgentsContinuationCandidates),
        "agents.continue_work" => Some(CapabilityToolId::AgentsContinueWork),
        "automation.auto_retry.latest" => Some(CapabilityToolId::AutomationAutoRetryLatest),
        "p080.diagnostics.get.v1" => Some(CapabilityToolId::P080DiagnosticsGet),
        "p080.reconcile.request.v1" => Some(CapabilityToolId::P080ReconcileRequest),
        "p080.clear_permanent_hold.v1" => Some(CapabilityToolId::P080ClearPermanentHold),
        // P083 lifecycle tools.
        "provider_session.shutdown" => Some(CapabilityToolId::ProviderSessionShutdown),
        "provider_session.mark_process_absent" => {
            Some(CapabilityToolId::ProviderSessionMarkProcessAbsent)
        }
        "p083.rollback_execution" => Some(CapabilityToolId::P083RollbackExecution),
        "p083.set_enforcement_mode" => Some(CapabilityToolId::P083SetEnforcementMode),
        "runs.retry" => Some(CapabilityToolId::RetryRun),
        "side_effects.force_reconcile" => Some(CapabilityToolId::SideEffectsForceReconcile),
        // P089: read-only temporary artifact inventory preview.
        "temp_artifacts.inventory.preview" => Some(CapabilityToolId::TempArtifactsInventoryPreview),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::{CapabilityToolId, ResourceTemplateId as R};
    use PrincipalClass as C;

    fn secure_principal_table_file(contents: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.path().join("principals.json");
        std::fs::write(&path, contents).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        (dir, path)
    }

    fn mk_entry(token: &str, id: &str, class: C, sp: Option<SurfacePolicies>) -> PrincipalEntry {
        PrincipalEntry {
            token: token.into(),
            id: id.into(),
            class,
            surface_policies: sp,
            ..Default::default()
        }
    }

    fn sp_gql(
        q: bool,
        s: bool,
        muts: Vec<String>,
        mcp: Option<&[&str]>,
    ) -> Option<SurfacePolicies> {
        Some(SurfacePolicies {
            graphql: Some(graphql_policy(q, s, muts)),
            mcp: mcp.map(|t| McpPolicy {
                allowed_tools: t.iter().map(|s| (*s).into()).collect(),
            }),
        })
    }

    fn sp_mcp(tools: &[&str]) -> Option<SurfacePolicies> {
        Some(SurfacePolicies {
            graphql: None,
            mcp: Some(McpPolicy {
                allowed_tools: tools.iter().map(|s| (*s).into()).collect(),
            }),
        })
    }

    fn assert_tools(p: &Principal, allowed: &[&str], denied: &[&str]) {
        for t in allowed {
            assert!(is_tool_allowed(p, t), "{} must allow {t}", p.id);
        }
        for t in denied {
            assert!(!is_tool_allowed(p, t), "{} must deny {t}", p.id);
        }
    }

    #[test]
    fn bootstrap_token_is_base64url_and_256_bit() {
        let (first, second) = (generate_bootstrap_token(), generate_bootstrap_token());
        assert_eq!(first.len(), 43);
        assert!(first
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
        assert_ne!(first, second);
    }

    #[test]
    fn principal_carries_typed_capability_sets() {
        let p = Principal::new("op", C::Operator);
        assert!(p.tool_capabilities.contains(&CapabilityToolId::RunsStart));
        assert!(p
            .tool_capabilities
            .contains(&CapabilityToolId::StewardRunAnalysis));
        assert!(p.resource_capabilities.contains(&R::StewardAnalysisEntity));
    }

    #[test]
    fn typed_filters_and_resource_match_share_principal_sets() {
        let observer = Principal::new("ob", C::Observer);
        let filtered = filter_tools(
            &observer,
            &[
                CapabilityToolId::RunsGet,
                CapabilityToolId::RunsStart,
                CapabilityToolId::StewardGetAnalysis,
            ],
        );
        assert_eq!(
            filtered,
            vec![
                CapabilityToolId::RunsGet,
                CapabilityToolId::StewardGetAnalysis
            ]
        );
        assert_eq!(
            match_resource_uri(
                &observer,
                "server-owned-artifacts-uri",
                test_resource_id_for_uri
            ),
            Some(R::ChainworksRunArtifacts)
        );
        assert_eq!(
            match_resource_uri(
                &Principal::new("ag", C::Agent),
                "server-owned-steward-uri",
                test_resource_id_for_uri
            ),
            None
        );
    }

    fn test_resource_id_for_uri(uri: &str) -> Option<R> {
        match uri {
            "server-owned-artifacts-uri" => Some(R::ChainworksRunArtifacts),
            "server-owned-steward-uri" => Some(R::StewardAnalysisEntity),
            _ => None,
        }
    }

    #[test]
    fn operator_has_all_tools() {
        assert_tools(
            &Principal::new("op", C::Operator),
            &[
                "runs.start",
                "runs.main_sync.request",
                "approvals.resolve",
                "stages.retry",
                "runs.resume_escalation_deadline",
                "runs.resume_escalation_chain",
            ],
            &[],
        );
    }

    #[test]
    fn agent_cannot_approve() {
        assert_tools(
            &Principal::new("ag", C::Agent),
            &[],
            &[
                "runs.start",
                "approvals.resolve",
                "stages.retry",
                "runs.main_sync.request",
                "runs.cancel",
                "runs.resume_escalation_deadline",
                "runs.resume_escalation_chain",
            ],
        );
    }

    #[test]
    fn observer_read_only() {
        assert_tools(
            &Principal::new("ob", C::Observer),
            &["runs.list"],
            &[
                "reports.get",
                "ideas.create",
                "runs.start",
                "runs.resume_escalation_deadline",
                "runs.resume_escalation_chain",
            ],
        );
    }

    #[test]
    fn reports_get_operator_only() {
        assert!(is_tool_allowed(
            &Principal::new("op", C::Operator),
            "reports.get"
        ));
        assert!(!is_tool_allowed(
            &Principal::new("ag", C::Agent),
            "reports.get"
        ));
        assert!(!is_tool_allowed(
            &Principal::new("ob", C::Observer),
            "reports.get"
        ));
    }

    #[test]
    fn resolve_bearer_works() {
        let table = PrincipalTable::single(mk_entry("tok-123", "test-op", C::Operator, None));
        let p = resolve_bearer("tok-123", &table).unwrap();
        assert_eq!((p.id.as_str(), p.class), ("test-op", C::Operator));
        assert!(resolve_bearer("bad-token", &table).is_err());
    }

    #[test]
    fn extract_bearer_token_works() {
        let valid = "a".repeat(32);
        assert_eq!(
            extract_bearer_token(&format!("Bearer {valid}")).unwrap(),
            valid
        );
        let mut ctl = "a".repeat(32);
        ctl.push('\x01');
        for bad in [
            "Basic abc123".into(),
            "Bearer ".into(),
            "Bearer abc123".into(),
            format!("Bearer {}", "a".repeat(4097)),
            format!("Bearer {}a b{}", "a".repeat(15), "a".repeat(14)),
            format!("Bearer {ctl}"),
            format!("  Bearer {valid}"),
        ] {
            assert!(extract_bearer_token(&bad).is_err());
        }
    }

    #[test]
    fn operator_has_steward_tools() {
        assert_tools(
            &Principal::new("op", C::Operator),
            &[
                "steward.run_analysis",
                "steward.list_analyses",
                "steward.get_analysis",
            ],
            &[],
        );
    }

    #[test]
    fn observer_has_read_only_steward_tools() {
        assert_tools(
            &Principal::new("ob", C::Observer),
            &["steward.list_analyses", "steward.get_analysis"],
            &["steward.run_analysis"],
        );
    }

    #[test]
    fn steward_analysis_resource_policy() {
        assert!(is_resource_allowed(
            &Principal::new("op", C::Operator),
            R::StewardAnalysisEntity
        ));
        assert!(!is_resource_allowed(
            &Principal::new("ag", C::Agent),
            R::StewardAnalysisEntity
        ));
        assert!(is_resource_allowed(
            &Principal::new("ob", C::Observer),
            R::StewardAnalysisEntity
        ));
    }

    #[test]
    fn agent_has_no_steward_tools() {
        assert_tools(
            &Principal::new("ag", C::Agent),
            &[],
            &[
                "steward.run_analysis",
                "steward.list_analyses",
                "steward.get_analysis",
            ],
        );
    }

    #[test]
    fn p086_agents_can_reach_continue_work_handler_for_lead_auto_validation() {
        assert!(is_tool_allowed(
            &Principal::new("agent-p086", C::Agent),
            "agents.continue_work"
        ));
        assert!(!is_tool_allowed(
            &Principal::new("observer-p086", C::Observer),
            "agents.continue_work"
        ));
    }

    #[test]
    fn observer_has_all_read_resources() {
        let ob = Principal::new("ob", C::Observer);
        for allowed in [
            R::RunEntity,
            R::IdeaEntity,
            R::StewardAnalysisEntity,
            R::ChainworksRuns,
            R::ChainworksIdeas,
            R::ChainworksApprovalsInbox,
            R::ChainworksRunStages,
            R::ChainworksRunArtifacts,
        ] {
            assert!(is_resource_allowed(&ob, allowed));
        }
        for denied in [
            R::ArtifactEntity,
            R::ReportEntity,
            R::ChainworksRunTempArtifactInventory,
        ] {
            assert!(!is_resource_allowed(&ob, denied));
        }
    }

    #[test]
    fn v2_validates_unified_ui_operator_table() {
        let entries = vec![
            mk_entry(
                "tok-read",
                "default-operator",
                C::Operator,
                sp_gql(true, true, approval_mutations(), Some(&[])),
            ),
            mk_entry(
                "tok-write",
                "ui_operator",
                C::Operator,
                sp_gql(true, true, approval_mutations(), Some(&[])),
            ),
        ];
        assert!(validate_v2_principals(&entries).is_ok());
    }

    #[test]
    fn legacy_default_operator_file_is_normalized_to_p072_ui_policy() {
        let (_dir, path) = secure_principal_table_file(
            r#"{"principals":[{"token":"legacy-token","id":"default-operator","class":"operator"}]}"#,
        );
        let table = PrincipalTable::load_or_bootstrap(&path).unwrap();
        assert_eq!(
            is_mutation_allowed_by_surface_policy(&table, "default-operator", "approveApproval"),
            Some(true)
        );
        assert_eq!(
            is_mutation_allowed_by_surface_policy(&table, "default-operator", "startRun"),
            Some(false)
        );
        assert_eq!(
            is_query_allowed_by_surface_policy(&table, "default-operator"),
            Some(true)
        );
        assert_eq!(
            is_subscription_allowed_by_surface_policy(&table, "default-operator"),
            Some(true)
        );
    }

    #[test]
    fn test_fixture_uses_approval_only_graphql_policy() {
        let table = PrincipalTable::test_fixture();
        for m in ["approveApproval", "rejectApproval"] {
            assert_eq!(
                is_mutation_allowed_by_surface_policy(&table, "test-operator", m),
                Some(true)
            );
        }
        for m in [
            "startRun",
            "approveStage",
            "rejectStage",
            "retryStage",
            "overrideLegacyDiscoveryPolicy",
            "cancelRun",
        ] {
            assert_eq!(
                is_mutation_allowed_by_surface_policy(&table, "test-operator", m),
                Some(false),
                "{m} must not be exposed by the default GraphQL test fixture"
            );
        }
    }

    #[test]
    fn v2_rejects_duplicate_ids() {
        let entries = vec![
            mk_entry("tok-1", "same-id", C::Operator, None),
            mk_entry("tok-2", "same-id", C::Operator, None),
        ];
        assert!(validate_v2_principals(&entries)
            .unwrap_err()
            .to_string()
            .contains("duplicate principal id"));
    }

    #[test]
    fn v2_rejects_duplicate_tokens() {
        let entries = vec![
            mk_entry("same-tok", "id-1", C::Operator, None),
            mk_entry("same-tok", "id-2", C::Operator, None),
        ];
        assert!(validate_v2_principals(&entries)
            .unwrap_err()
            .to_string()
            .contains("duplicate token"));
    }

    #[test]
    fn v2_rejects_unknown_mutation_name() {
        let entries = vec![mk_entry(
            "tok",
            "ui_operator",
            C::Operator,
            sp_gql(
                true,
                true,
                vec![
                    "approveApproval".into(),
                    "rejectApproval".into(),
                    "startRun".into(),
                ],
                None,
            ),
        )];
        assert!(validate_v2_principals(&entries)
            .unwrap_err()
            .to_string()
            .contains("unknown mutation"));
    }

    #[test]
    fn v2_rejects_default_operator_with_non_approval_mutations() {
        let entries = vec![mk_entry(
            "tok",
            "default-operator",
            C::Operator,
            sp_gql(true, true, vec!["approveApproval".into()], None),
        )];
        assert!(validate_v2_principals(&entries)
            .unwrap_err()
            .to_string()
            .contains("default-operator must allow either the approval mutation set"));
    }

    #[test]
    fn v2_rejects_ui_operator_with_wrong_mutations() {
        let entries = vec![mk_entry(
            "tok",
            "ui_operator",
            C::Operator,
            sp_gql(false, false, vec!["approveApproval".into()], None),
        )];
        assert!(validate_v2_principals(&entries)
            .unwrap_err()
            .to_string()
            .contains("ui_operator must allow exactly"));
    }

    #[test]
    fn v2_rejects_ui_operator_with_mcp_tools() {
        let entries = vec![mk_entry(
            "tok",
            "ui_operator",
            C::Operator,
            sp_gql(true, true, approval_mutations(), Some(&["runs.start"])),
        )];
        assert!(validate_v2_principals(&entries)
            .unwrap_err()
            .to_string()
            .contains("must not allow MCP tools"));
    }

    #[test]
    fn find_principal_by_id_returns_principal() {
        let table = PrincipalTable {
            entries: vec![
                mk_entry("tok-1", "default-operator", C::Operator, None),
                mk_entry("tok-2", "ui_operator", C::Operator, None),
            ],
        };
        assert!(find_principal_by_id(&table, "default-operator").is_some());
        assert!(find_principal_by_id(&table, "ui_operator").is_some());
        assert!(find_principal_by_id(&table, "nonexistent").is_none());
    }

    #[test]
    fn is_mutation_allowed_by_surface_policy_checks() {
        let table = PrincipalTable {
            entries: vec![
                mk_entry(
                    "tok-1",
                    "default-operator",
                    C::Operator,
                    sp_gql(true, true, approval_mutations(), None),
                ),
                mk_entry(
                    "tok-2",
                    "ui_operator",
                    C::Operator,
                    sp_gql(true, true, approval_mutations(), None),
                ),
            ],
        };
        for (id, m, exp) in [
            ("default-operator", "approveApproval", Some(true)),
            ("default-operator", "startRun", Some(false)),
            ("ui_operator", "approveApproval", Some(true)),
            ("ui_operator", "rejectApproval", Some(true)),
            ("ui_operator", "startRun", Some(false)),
            ("nonexistent", "approveApproval", None),
        ] {
            assert_eq!(is_mutation_allowed_by_surface_policy(&table, id, m), exp);
        }
    }

    #[test]
    fn resolve_bearer_applies_v2_mcp_surface_policy() {
        let table = PrincipalTable {
            entries: vec![
                mk_entry(
                    "tok-read",
                    "default-operator",
                    C::Operator,
                    sp_gql(
                        true,
                        true,
                        approval_mutations(),
                        Some(&["runs.list", "runs.get"]),
                    ),
                ),
                mk_entry(
                    "tok-ui",
                    "ui_operator",
                    C::Operator,
                    sp_gql(true, true, approval_mutations(), Some(&[])),
                ),
            ],
        };
        assert_tools(
            &resolve_bearer("tok-read", &table).unwrap(),
            &["runs.list", "runs.get"],
            &["runs.start"],
        );
        assert_tools(
            &resolve_bearer("tok-ui", &table).unwrap(),
            &[],
            &["approvals.resolve", "runs.list"],
        );
    }

    #[test]
    fn v2_rejects_unknown_mcp_tool_name() {
        let entries = vec![mk_entry(
            "tok",
            "default-operator",
            C::Operator,
            sp_gql(true, true, approval_mutations(), Some(&["runs.lsit"])),
        )];
        assert!(validate_v2_principals(&entries)
            .unwrap_err()
            .to_string()
            .contains("unknown MCP tool"));
    }

    #[test]
    fn v2_accepts_workflow_loop_budget_extend_mcp_tool_name() {
        let entries = vec![mk_entry(
            "tok",
            "default-operator",
            C::Operator,
            sp_gql(
                true,
                true,
                approval_mutations(),
                Some(&["workflow_loop_budget.extend"]),
            ),
        )];
        validate_v2_principals(&entries).unwrap();
        assert!(is_tool_allowed(
            &Principal::from_entry(&entries[0]),
            "workflow_loop_budget.extend"
        ));
    }

    #[test]
    fn is_query_allowed_by_surface_policy_checks() {
        let table = PrincipalTable {
            entries: vec![
                mk_entry(
                    "tok-read",
                    "default-operator",
                    C::Operator,
                    sp_gql(true, true, approval_mutations(), None),
                ),
                mk_entry(
                    "tok-ui",
                    "ui_operator",
                    C::Operator,
                    sp_gql(true, true, approval_mutations(), None),
                ),
                mk_entry("tok-v1", "v1-operator", C::Operator, None),
            ],
        };
        for (id, exp) in [
            ("default-operator", Some(true)),
            ("ui_operator", Some(true)),
            ("v1-operator", None),
        ] {
            assert_eq!(is_query_allowed_by_surface_policy(&table, id), exp);
            assert_eq!(is_subscription_allowed_by_surface_policy(&table, id), exp);
        }
    }

    #[test]
    fn caller_class_derives_ui_operator_from_operator_principal() {
        assert_eq!(
            derive_caller_class(&Principal::new("op", C::Operator)),
            CallerClass::UiOperator
        );
        assert_eq!(CallerClass::UiOperator.as_str(), "ui_operator");
    }

    #[test]
    fn caller_class_derives_agent_operator_from_agent_principal() {
        assert_eq!(
            derive_caller_class(&Principal::new("ag", C::Agent)),
            CallerClass::AgentOperator
        );
        assert_eq!(CallerClass::AgentOperator.as_str(), "agent_operator");
    }

    #[test]
    fn caller_class_derives_observer_from_observer_principal() {
        assert_eq!(
            derive_caller_class(&Principal::new("ob", C::Observer)),
            CallerClass::Observer
        );
        assert_eq!(CallerClass::Observer.as_str(), "observer");
    }

    #[test]
    fn caller_class_resolve_for_token_derives_correctly() {
        let table = PrincipalTable {
            entries: vec![
                mk_entry("tok-op", "default-operator", C::Operator, None),
                mk_entry("tok-ag", "default-agent", C::Agent, None),
                mk_entry("tok-ob", "default-observer", C::Observer, None),
            ],
        };
        assert_eq!(
            resolve_caller_class_for_token(&table, "tok-op"),
            Some(CallerClass::UiOperator)
        );
        assert_eq!(
            resolve_caller_class_for_token(&table, "tok-ag"),
            Some(CallerClass::AgentOperator)
        );
        assert_eq!(
            resolve_caller_class_for_token(&table, "tok-ob"),
            Some(CallerClass::Observer)
        );
        assert_eq!(
            resolve_caller_class_for_token(&table, "unknown-token"),
            None
        );
    }

    #[test]
    fn v3_principal_table_rejects_unknown_schema_version() {
        for bad in [0u32, 99u32] {
            let (_dir, path) = secure_principal_table_file(&format!(
                r#"{{"schema_version": {bad}, "principals": [{{"token": "t", "id": "i", "class": "operator"}}]}}"#
            ));
            let err = PrincipalTable::load_or_bootstrap(&path)
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("unsupported schema_version")
                    || err.contains("unknown schema_version"),
                "{err}"
            );
        }
    }

    #[test]
    fn v3_principal_table_derives_caller_class_not_stored() {
        let (_dir, path) = secure_principal_table_file(
            r#"{"schema_version":3,"principals":[{"token":"tok-auto-v3","id":"auto-agent","class":"agent","caller_class":"automation"}]}"#,
        );
        let err = PrincipalTable::load_or_bootstrap(&path)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("caller_class") || err.contains("unknown field"),
            "{err}"
        );
    }

    #[test]
    fn v3_principal_without_surface_policies_is_rejected() {
        let (_dir, path) = secure_principal_table_file(
            r#"{"schema_version":3,"principals":[{"token":"tok-agent-v3","id":"agent-v3","class":"agent"}]}"#,
        );
        assert!(PrincipalTable::load_or_bootstrap(&path)
            .unwrap_err()
            .to_string()
            .contains("surface_policies"));
    }

    #[test]
    fn v3_principal_with_explicit_surface_policies_loads_as_agent_operator() {
        let (_dir, path) = secure_principal_table_file(
            r#"{"schema_version":3,"principals":[{"token":"tok-agent-v3","id":"agent-v3","class":"agent","surface_policies":{"mcp":{"allowed_tools":[]}}}]}"#,
        );
        let table = PrincipalTable::load_or_bootstrap(&path).unwrap();
        assert_eq!(
            resolve_caller_class_for_token(&table, "tok-agent-v3"),
            Some(CallerClass::AgentOperator)
        );
    }

    #[test]
    fn existing_principal_load_does_not_create_missing_file_or_directory() {
        // boundary-no-op: read-only loading forbids bootstrap; capability and caller-class policy remain unchanged.
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("missing-auth/principals.json");
        assert!(PrincipalTable::load_existing(&nested).is_err());
        assert!(!nested.parent().unwrap().exists());
        let path = dir.path().join("principals.json");
        assert!(PrincipalTable::load_existing(&path).is_err());
        assert!(!path.exists());
        PrincipalTable::load_or_bootstrap(&path).unwrap();
        let original = std::fs::read(&path).unwrap();
        PrincipalTable::load_existing(&path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), original);
        std::fs::remove_file(&path).unwrap();
        assert!(PrincipalTable::load_existing(&path).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn bootstrap_emits_schema_version_3() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("principals.json");
        PrincipalTable::load_or_bootstrap(&path).unwrap();
        let parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(parsed["schema_version"].as_u64(), Some(3));
    }

    #[test]
    fn p083_bootstrap_uses_approval_only_and_full_set_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("principals.json");
        assert_eq!(
            PrincipalTable::load_or_bootstrap(&path)
                .unwrap()
                .entries
                .len(),
            1
        );
        let table2 = PrincipalTable::load_or_bootstrap(&path).unwrap();
        assert_eq!(table2.entries.len(), 1);
        let mut mutations = table2.entries[0]
            .surface_policies
            .as_ref()
            .and_then(|p| p.graphql.as_ref())
            .map(|g| g.allowed_mutations.clone())
            .unwrap_or_default();
        mutations.sort();
        assert_eq!(mutations, vec!["approveApproval", "rejectApproval"]);
        assert!(!mutations.iter().any(|m| m == "providerSessionShutdown"));
        #[cfg(unix)]
        {
            let (_dir2, path2) = secure_principal_table_file(
                r#"{"schema_version":3,"principals":[{"token":"tok-operator-compat-xxxxxxxxxxxxxxxx","id":"default-operator","class":"operator","surface_policies":{"graphql":{"allow_queries":true,"allow_subscriptions":true,"allowed_mutations":["approveApproval","rejectApproval","providerSessionShutdown","p083MarkProviderSessionProcessAbsent","p083RollbackExecution","p083SetEnforcementMode"]},"mcp":{"allowed_tools":[]}}}]}"#,
            );
            assert_eq!(
                PrincipalTable::load_or_bootstrap(&path2)
                    .unwrap()
                    .entries
                    .len(),
                1
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn p081_principals_file_rejects_hard_links_and_non_private_parent_dir() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, path) = secure_principal_table_file(
            r#"{"schema_version":3,"principals":[{"token":"tok-operator-v3-xxxxxxxxxxxxxxxx","id":"operator-v3","class":"operator","surface_policies":{"graphql":{"allowed_operations":["query","subscription"]},"mcp":{"allowed_tools":["runtime.health"]}}}]}"#,
        );
        let hard_link = dir.path().join("principals-hardlink.json");
        std::fs::hard_link(&path, &hard_link).unwrap();
        assert!(PrincipalTable::load_or_bootstrap(&path)
            .unwrap_err()
            .to_string()
            .contains("hard-linked"));
        std::fs::remove_file(hard_link).unwrap();
        let public_dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(public_dir.path(), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let public_path = public_dir.path().join("principals.json");
        std::fs::copy(&path, &public_path).unwrap();
        std::fs::set_permissions(&public_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(PrincipalTable::load_or_bootstrap(&public_path)
            .unwrap_err()
            .to_string()
            .contains("parent directory must have mode 0700"));
    }

    #[test]
    fn caller_class_display_matches_as_str() {
        for cc in [
            CallerClass::UiOperator,
            CallerClass::AgentOperator,
            CallerClass::Automation,
            CallerClass::Observer,
            CallerClass::DeveloperBreakGlass,
        ] {
            assert_eq!(cc.to_string(), cc.as_str());
        }
    }

    #[test]
    fn derive_caller_class_for_mcp_maps_operator_to_agent_operator() {
        assert_eq!(
            derive_caller_class_for_mcp(&Principal::new("op", C::Operator)),
            CallerClass::AgentOperator
        );
        assert_eq!(
            derive_caller_class_for_mcp(&Principal::new("ag", C::Agent)),
            CallerClass::AgentOperator
        );
        assert_eq!(
            derive_caller_class_for_mcp(&Principal::new("ob", C::Observer)),
            CallerClass::Observer
        );
    }

    #[test]
    fn derive_caller_class_for_mcp_respects_override() {
        let mut auto = Principal::new("auto-agent", C::Agent);
        auto.caller_class_override = Some(CallerClass::Automation);
        assert_eq!(derive_caller_class_for_mcp(&auto), CallerClass::Automation);
        let mut bg = Principal::new("bg-op", C::Operator);
        bg.caller_class_override = Some(CallerClass::DeveloperBreakGlass);
        assert_eq!(
            derive_caller_class_for_mcp(&bg),
            CallerClass::DeveloperBreakGlass
        );
    }

    #[test]
    fn derive_caller_class_respects_override() {
        let mut auto = Principal::new("auto-agent", C::Agent);
        auto.caller_class_override = Some(CallerClass::Automation);
        assert_eq!(derive_caller_class(&auto), CallerClass::Automation);
    }

    #[test]
    fn p078_effects_tools_are_operator_only() {
        let (op, ag, ob) = (
            Principal::new("op", C::Operator),
            Principal::new("ag", C::Agent),
            Principal::new("ob", C::Observer),
        );
        let tools = [
            "effects.list",
            "effects.inspect",
            "effects.reconcile",
            "effects.mark_conflict",
            "effects.mark_unrecoverable",
            "effects.clear_after_manual_verification",
        ];
        assert_tools(&op, &tools, &[]);
        assert_tools(&ag, &[], &tools);
        assert_tools(&ob, &[], &tools);
    }

    #[test]
    fn p089_temp_artifacts_inventory_preview_surface_policy() {
        let tool = "temp_artifacts.inventory.preview";
        assert!(is_tool_allowed(&Principal::new("op", C::Operator), tool));
        assert!(!is_tool_allowed(&Principal::new("ob", C::Observer), tool));
        assert!(!is_tool_allowed(&Principal::new("ag", C::Agent), tool));
    }

    #[test]
    fn high_002_bootstrap_log_does_not_contain_token() {
        use std::sync::{Arc, Mutex};
        struct BufWriter(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for BufWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let log_buf: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let w = log_buf.clone();
        let _guard = tracing::subscriber::set_default(
            tracing_subscriber::fmt::fmt()
                .with_writer(move || BufWriter(w.clone()))
                .finish(),
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("principals.json");
        PrincipalTable::load_or_bootstrap(&path).unwrap();
        let parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let token = parsed["principals"][0]["token"].as_str().unwrap();
        assert!(!String::from_utf8_lossy(&log_buf.lock().unwrap()).contains(token));
    }

    #[test]
    fn high_001_graphql_only_principal_has_no_mcp_tools() {
        let table = PrincipalTable::single(mk_entry(
            "tok-graphql-only",
            "graphql-only-operator",
            C::Operator,
            sp_gql(true, true, approval_mutations(), None),
        ));
        assert!(resolve_bearer("tok-graphql-only", &table)
            .unwrap()
            .tool_capabilities
            .is_empty());
    }

    #[test]
    fn sec001_surface_policies_with_mcp_tools_controls_tool_capabilities() {
        let table = PrincipalTable::single(mk_entry(
            "tok-agent-mcp",
            "agent-mcp",
            C::Agent,
            sp_mcp(&["runs.list"]),
        ));
        let p = resolve_bearer("tok-agent-mcp", &table).unwrap();
        assert!(is_tool_allowed(&p, "runs.list"));
        assert!(p.resource_capabilities.is_empty());
    }

    #[test]
    fn sec001_surface_policies_without_mcp_zeros_tool_capabilities() {
        let table = PrincipalTable::single(mk_entry(
            "tok-graphql-only-res",
            "graphql-only-res",
            C::Operator,
            sp_gql(true, true, approval_mutations(), None),
        ));
        let p = resolve_bearer("tok-graphql-only-res", &table).unwrap();
        assert!(p.tool_capabilities.is_empty() && p.resource_capabilities.is_empty());
    }

    #[test]
    fn high_001_test_fixture_has_no_mcp_tools() {
        let table = PrincipalTable::test_fixture();
        assert!(resolve_bearer("test-token-xxxxxxxxxxxxxxxxxxxxx", &table)
            .unwrap()
            .tool_capabilities
            .is_empty());
    }

    #[test]
    fn high_001_surface_policies_no_mcp_stanza_zeros_resources() {
        let table = PrincipalTable::test_fixture();
        assert!(resolve_bearer("test-token-xxxxxxxxxxxxxxxxxxxxx", &table)
            .unwrap()
            .resource_capabilities
            .is_empty());
    }

    #[test]
    fn high_001_default_operator_empty_tools_zeros_resources() {
        let table = PrincipalTable::single(mk_entry(
            "tok-default-op",
            "default-operator",
            C::Operator,
            sp_gql(true, true, approval_mutations(), Some(&[])),
        ));
        let p = resolve_bearer("tok-default-op", &table).unwrap();
        assert!(p.tool_capabilities.is_empty() && p.resource_capabilities.is_empty());
    }

    #[test]
    fn sec004_observer_cannot_access_mcp_storage_diagnostics() {
        let (ob, op) = (
            Principal::new("observer-sec004", C::Observer),
            Principal::new("operator-sec004", C::Operator),
        );
        for tool in [
            CapabilityToolId::StorageHealth,
            CapabilityToolId::StorageWritePressure,
            CapabilityToolId::StorageEvidenceSpoolSummary,
            CapabilityToolId::StorageReconcileEvidenceOrphans,
        ] {
            assert!(!ob.tool_capabilities.contains(&tool));
            assert!(op.tool_capabilities.contains(&tool));
        }
    }

    fn base_entry() -> PrincipalEntry {
        mk_entry("tok-expiry-test", "expiry-test", C::Operator, None)
    }

    #[test]
    fn sec_h001_expired_token_returns_unknown() {
        let table = PrincipalTable::single(PrincipalEntry {
            expires_at_ms: Some(chrono::Utc::now().timestamp_millis() - 60_000),
            ..base_entry()
        });
        assert!(matches!(
            resolve_bearer("tok-expiry-test", &table),
            Err(AuthError::UnknownToken)
        ));
    }

    #[test]
    fn sec_h001_disabled_token_returns_unknown() {
        let table = PrincipalTable::single(PrincipalEntry {
            disabled: Some(true),
            ..base_entry()
        });
        assert!(matches!(
            resolve_bearer("tok-expiry-test", &table),
            Err(AuthError::UnknownToken)
        ));
    }

    #[test]
    fn sec_h001_not_yet_valid_token_returns_unknown() {
        let table = PrincipalTable::single(PrincipalEntry {
            not_before_ms: Some(chrono::Utc::now().timestamp_millis() + 3_600_000),
            ..base_entry()
        });
        assert!(matches!(
            resolve_bearer("tok-expiry-test", &table),
            Err(AuthError::UnknownToken)
        ));
    }

    #[test]
    fn sec_h001_valid_future_expiry_resolves() {
        let table = PrincipalTable::single(PrincipalEntry {
            expires_at_ms: Some(chrono::Utc::now().timestamp_millis() + 3_600_000),
            ..base_entry()
        });
        assert!(resolve_bearer("tok-expiry-test", &table).is_ok());
    }

    #[test]
    fn sec_p080_001_read_only_operator_has_no_resource_capabilities() {
        let ro = Principal::new("p080-ro", C::ReadOnlyOperator);
        for id in all_resource_templates() {
            assert!(!is_resource_allowed(&ro, id));
        }
        assert!(ro.resource_capabilities.is_empty());
    }

    #[test]
    fn sec_p080_read_only_operator_tool_capabilities() {
        let ro = Principal::new("p080-ro", C::ReadOnlyOperator);
        assert_tools(
            &ro,
            &["p080.diagnostics.get.v1", "p080.reconcile.request.v1"],
            &[
                "p080.clear_permanent_hold.v1",
                "ideas.list",
                "runs.list",
                "runs.get",
                "reports.get",
                "runs.start",
                "ideas.create",
                "approvals.resolve",
                "runs.cancel",
            ],
        );
        assert_eq!(ro.tool_capabilities.len(), 2);
    }

    #[test]
    fn sec_p080_001_read_only_operator_resource_isolation_from_operator() {
        let (op, ro) = (
            Principal::new("op", C::Operator),
            Principal::new("p080-ro", C::ReadOnlyOperator),
        );
        for id in [R::RunEntity, R::ArtifactEntity, R::ReportEntity] {
            assert!(is_resource_allowed(&op, id));
        }
        for id in [
            R::RunEntity,
            R::IdeaEntity,
            R::ArtifactEntity,
            R::ReportEntity,
            R::ChainworksRuns,
            R::ChainworksIdeas,
            R::ChainworksApprovalsInbox,
            R::ChainworksRunStages,
            R::ChainworksRunArtifacts,
            R::StewardAnalysisEntity,
        ] {
            assert!(!is_resource_allowed(&ro, id));
        }
    }

    #[test]
    fn sec_h001_caller_class_expired_token_returns_none() {
        let table = PrincipalTable::single(PrincipalEntry {
            expires_at_ms: Some(chrono::Utc::now().timestamp_millis() - 60_000),
            ..base_entry()
        });
        assert!(resolve_caller_class_for_token(&table, "tok-expiry-test").is_none());
    }

    #[test]
    fn sec_high_001_narrow_tool_operator_gets_no_resource_access() {
        let tok = "tok-p080-only-xxxxxxxxxxxxxxxxxxx";
        let table = PrincipalTable::single(mk_entry(
            tok,
            "p080-diagnostic-only",
            C::Operator,
            sp_mcp(&["p080.diagnostics.get.v1", "p080.reconcile.request.v1"]),
        ));
        let p = resolve_bearer(tok, &table).unwrap();
        assert_tools(
            &p,
            &["p080.diagnostics.get.v1", "p080.reconcile.request.v1"],
            &["runs.start", "runs.list", "approvals.resolve"],
        );
        for id in all_resource_templates() {
            assert!(!is_resource_allowed(&p, id));
        }
    }

    #[test]
    fn sec_high_001_empty_tool_list_operator_gets_no_resource_access() {
        let tok = "tok-empty-tools-xxxxxxxxxxxxxxxxxxx";
        let table = PrincipalTable::single(mk_entry(
            tok,
            "empty-tools-operator",
            C::Operator,
            sp_mcp(&[]),
        ));
        let p = resolve_bearer(tok, &table).unwrap();
        for id in all_resource_templates() {
            assert!(!is_resource_allowed(&p, id));
        }
    }

    #[test]
    fn p080_run_scope_operator_always_allowed() {
        let mut p = Principal::new("op", C::Operator);
        p.run_scope = Some(vec!["run-a".into()]);
        assert!(check_p080_run_scope(&p, Some("run-z")).is_ok());
        assert!(check_p080_run_scope(&p, None).is_ok());
    }

    #[test]
    fn p080_run_scope_scoped_principal_allows_authorized_run() {
        let mut p = Principal::new("ro", C::ReadOnlyOperator);
        p.run_scope = Some(vec!["run-allowed".into(), "run-also-ok".into()]);
        assert!(check_p080_run_scope(&p, Some("run-allowed")).is_ok());
        assert!(check_p080_run_scope(&p, Some("run-also-ok")).is_ok());
    }

    #[test]
    fn p080_run_scope_scoped_principal_rejects_unauthorized_run() {
        let mut p = Principal::new("ro", C::ReadOnlyOperator);
        p.run_scope = Some(vec!["run-allowed".into()]);
        assert!(check_p080_run_scope(&p, Some("run-other")).is_err());
    }

    #[test]
    fn p080_run_scope_scoped_principal_rejects_no_run_id() {
        let mut p = Principal::new("ro", C::ReadOnlyOperator);
        p.run_scope = Some(vec!["run-allowed".into()]);
        assert!(check_p080_run_scope(&p, None).is_err());
    }

    #[test]
    fn p080_run_scope_empty_scope_rejects_all() {
        let mut p = Principal::new("agent", C::Agent);
        p.run_scope = Some(vec![]);
        assert!(check_p080_run_scope(&p, Some("any-run")).is_err());
        assert!(check_p080_run_scope(&p, None).is_err());
    }

    #[test]
    fn p080_run_scope_unscoped_restricted_principal_rejects() {
        let p = Principal::new("ro", C::ReadOnlyOperator);
        let err_none = check_p080_run_scope(&p, None);
        assert!(err_none.is_err());
        assert!(check_p080_run_scope(&p, Some("any-run")).is_err());
        assert!(err_none.unwrap_err().contains("auth_scope_required"));
        assert!(check_p080_run_scope(&Principal::new("agent1", C::Agent), Some("run-x")).is_err());
    }

    #[test]
    fn p080_run_scope_round_trips_through_principal_table() {
        let (_dir, path) = secure_principal_table_file(
            r#"{"schema_version":3,"principals":[{"token":"ro-scoped-token-xxxxxxxxxxxxxxxxxx","id":"ro-scoped","class":"read_only_operator","surface_policies":{"mcp":{"allowed_tools":["p080.diagnostics.get.v1"]}},"run_scope":["run-abc-123"]}]}"#,
        );
        let table = PrincipalTable::load_or_bootstrap(&path).unwrap();
        let p = resolve_bearer("ro-scoped-token-xxxxxxxxxxxxxxxxxx", &table).unwrap();
        assert_eq!(
            p.run_scope.as_deref(),
            Some(["run-abc-123".to_string()].as_slice())
        );
        assert!(check_p080_run_scope(&p, Some("run-abc-123")).is_ok());
        assert!(check_p080_run_scope(&p, Some("run-other")).is_err());
    }

    #[test]
    fn live_principal_source_revalidates_revoked_disabled_and_rescoped_credentials() {
        let tok = "live-reload-token-xxxxxxxxxxxxxxx";
        let source = LivePrincipalSource::new(PrincipalTable::test_fixture_with_class(
            tok,
            "live-operator",
            C::Operator,
        ));
        assert_eq!(source.resolve_bearer(tok).unwrap().class, C::Operator);
        source.update(PrincipalTable { entries: vec![] });
        assert!(matches!(
            source.resolve_bearer(tok),
            Err(AuthError::UnknownToken)
        ));
        source.update(PrincipalTable::test_fixture_disabled_token(
            tok,
            "disabled-operator",
        ));
        assert!(matches!(
            source.resolve_bearer(tok),
            Err(AuthError::UnknownToken)
        ));
        source.update(PrincipalTable::test_fixture_with_class(
            tok,
            "rescoped-agent",
            C::Agent,
        ));
        let rescoped = source.resolve_bearer(tok).unwrap();
        assert_eq!(rescoped.class, C::Agent);
        assert!(!is_tool_allowed(&rescoped, "approvals.resolve"));
    }
}
