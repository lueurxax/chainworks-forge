pub const IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID: &str = "implementation_self_assessment_v2";
pub const IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH: &str =
    "implementation/self-assessment.json";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractParseContext {
    pub run_id: String,
    pub run_age: Option<String>,
    pub declared_contract_id: Option<String>,
    pub canonical_artifact_path: String,
    pub raw_artifact_path: Option<String>,
    pub source_generation_id: Option<String>,
    pub artifact_created_at: Option<DateTime<Utc>>,
    pub v2_generation_seen_for_run: bool,
    pub legacy_v1_generation_available: bool,
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum HandoffOwnerClass {
        Docs => "docs",
        ManualEvidence => "manual_evidence",
        Release => "release",
        Ops => "ops",
        Product => "product",
        HumanOperator => "human_operator",
        Unknown => "unknown",
    }
    as_str(&self);
    parse_error("unknown handoff owner_class: ");
}

crate::enum_text::impl_text_codec! {
    #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ImplementationSelfAssessmentStatus {
        Invalid => "invalid",
        NeedsCodeFixes => "needs_code_fixes",
        Blocked => "blocked",
        HandoffRequired => "handoff_required",
        Complete => "complete",
        #[default]
        Unknown => "unknown",
    }
    as_str(&self);
    parse_error("unknown implementation self-assessment status: ");
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationIssue {
    pub code: String,
    pub message: String,
    pub pointer: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetStageSummary {
    pub target_stage: String,
    pub count: usize,
    pub blocking_review_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemainingCodeTaskSummary {
    pub summary: String,
    pub owner: String,
    pub blocking: bool,
    pub evidence: String,
    pub source_pointer: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffTaskSummary {
    pub summary: String,
    pub owner_class: HandoffOwnerClass,
    pub target_stage: String,
    pub blocking_review: bool,
    pub evidence: String,
    pub source_pointer: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImplementationSelfAssessmentSummary {
    pub contract_id: String,
    pub artifact_path: String,
    pub status: ImplementationSelfAssessmentStatus,
    pub implementation_complete: Option<bool>,
    pub verification_green: Option<bool>,
    pub remaining_code_task_count: Option<usize>,
    pub blocking_remaining_code_task_count: Option<usize>,
    pub handoff_task_count: Option<usize>,
    pub blocking_review_handoff_task_count: Option<usize>,
    pub owner_class_counts: BTreeMap<String, usize>,
    pub target_stage_summaries: Vec<TargetStageSummary>,
    pub remaining_code_tasks: Vec<RemainingCodeTaskSummary>,
    pub handoff_tasks: Vec<HandoffTaskSummary>,
    pub known_risks: Vec<String>,
    pub tests_run: Vec<String>,
    pub docs_impacted: Vec<String>,
    pub validation_errors: Vec<ValidationIssue>,
    pub warnings: Vec<ValidationIssue>,
    pub raw_artifact_available: bool,
}

fn resolve_artifact_path(context: &ContractParseContext) -> String {
    if context.canonical_artifact_path.trim().is_empty() {
        IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH.to_string()
    } else {
        context.canonical_artifact_path.clone()
    }
}

pub fn parse_implementation_self_assessment_v2(
    raw_json: &Value,
    context: ContractParseContext,
) -> ImplementationSelfAssessmentSummary {
    let mut builder = SummaryBuilder::new(resolve_artifact_path(&context), !raw_json.is_null());

    if raw_json.is_null() {
        builder.status = ImplementationSelfAssessmentStatus::Unknown;
        return builder.finish();
    }

    let declared_v2 = context.declared_contract_id.as_deref()
        == Some(IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID);
    let looks_v2 = looks_like_v2(raw_json);

    if looks_v2 && !declared_v2 {
        builder.error(
            "raw_only_v2_artifact",
            "v2-shaped artifact is missing the implementation_self_assessment_v2 contract declaration",
            "",
        );
    }

    if declared_v2 || looks_v2 {
        parse_v2(raw_json, &mut builder);
    } else if let Some(seemingly_complete) = raw_json
        .as_object()
        .and_then(|object| object.get("seemingly_complete"))
        .and_then(Value::as_bool)
    {
        builder.implementation_complete = Some(seemingly_complete);
        builder.v1_dimensions_unavailable = true;
        builder.warn(
            "legacy_v1_compatibility",
            "mapped legacy seemingly_complete to implementation_complete for compatibility",
            "/seemingly_complete",
        );
        builder.warn(
            "legacy_v1_dimensions_unavailable",
            "legacy implementation_self_assessment cannot express handoff, blocking-code-task, or blocked-verification dimensions",
            "",
        );
    } else {
        builder.status = ImplementationSelfAssessmentStatus::Unknown;
        return builder.finish();
    }

    builder.derive_status();
    builder.finish()
}

pub fn invalid_implementation_self_assessment_summary(
    context: ContractParseContext,
    code: impl Into<String>,
    message: impl Into<String>,
    pointer: impl Into<String>,
) -> ImplementationSelfAssessmentSummary {
    let mut builder = SummaryBuilder::new(resolve_artifact_path(&context), true);
    builder.status = ImplementationSelfAssessmentStatus::Invalid;
    builder.error(code, message, pointer);
    builder.finish()
}

fn parse_v2(raw_json: &Value, builder: &mut SummaryBuilder) {
    let Some(object) = raw_json.as_object() else {
        builder.error("expected_object", "artifact must be a JSON object", "");
        return;
    };

    builder.implementation_complete = required_bool(object, "implementation_complete", "", builder);
    builder.verification_green = required_bool(object, "verification_green", "", builder);
    builder.remaining_code_tasks = required_remaining_code_tasks(object, builder);
    builder.handoff_tasks = required_handoff_tasks(object, builder);
    builder.known_risks = required_display_array(object, "known_risks", builder);
    builder.tests_run = required_display_array(object, "tests_run", builder);
    builder.docs_impacted = required_display_array(object, "docs_impacted", builder);
    builder.add_suspicious_classification_warnings();
}

fn require_field<'a>(
    object: &'a serde_json::Map<String, Value>,
    field: &str,
    pointer: &str,
    builder: &mut SummaryBuilder,
) -> Option<&'a Value> {
    match object.get(field) {
        Some(value) => Some(value),
        None => {
            builder.error(
                "missing_required_field",
                format!("required field {field} is missing"),
                pointer,
            );
            None
        }
    }
}

fn required_array<'a>(
    object: &'a serde_json::Map<String, Value>,
    field: &str,
    builder: &mut SummaryBuilder,
) -> Option<&'a [Value]> {
    let ptr = format!("/{field}");
    match require_field(object, field, &ptr, builder)? {
        Value::Array(items) => Some(items),
        _ => {
            builder.error("expected_array", format!("{field} must be an array"), ptr);
            None
        }
    }
}

fn required_bool(
    object: &serde_json::Map<String, Value>,
    field: &str,
    parent_pointer: &str,
    builder: &mut SummaryBuilder,
) -> Option<bool> {
    let ptr = format!("{parent_pointer}/{field}");
    match require_field(object, field, &ptr, builder)? {
        Value::Bool(v) => Some(*v),
        _ => {
            builder.error(
                "expected_bool",
                format!("required field {field} must be a boolean"),
                ptr,
            );
            None
        }
    }
}

fn required_remaining_code_tasks(
    object: &serde_json::Map<String, Value>,
    builder: &mut SummaryBuilder,
) -> Vec<RemainingCodeTaskSummary> {
    let Some(items) = required_array(object, "remaining_code_tasks", builder) else {
        return Vec::new();
    };
    let mut tasks = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let ptr = format!("/remaining_code_tasks/{index}");
        let Some(obj) = item.as_object() else {
            builder.error(
                "expected_object",
                "remaining_code_tasks entries must be objects",
                &ptr,
            );
            continue;
        };
        let summary = required_non_empty_string(obj, "summary", &ptr, builder);
        let owner = required_non_empty_string(obj, "owner", &ptr, builder);
        let blocking = required_bool(obj, "blocking", &ptr, builder);
        let evidence = required_non_empty_string(obj, "evidence", &ptr, builder);
        if let (Some(summary), Some(owner), Some(blocking), Some(evidence)) =
            (summary, owner, blocking, evidence)
        {
            tasks.push(RemainingCodeTaskSummary {
                summary,
                owner,
                blocking,
                evidence,
                source_pointer: ptr,
            });
        }
    }
    tasks
}

fn required_handoff_tasks(
    object: &serde_json::Map<String, Value>,
    builder: &mut SummaryBuilder,
) -> Vec<HandoffTaskSummary> {
    let Some(items) = required_array(object, "handoff_tasks", builder) else {
        return Vec::new();
    };
    let mut tasks = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let ptr = format!("/handoff_tasks/{index}");
        let Some(obj) = item.as_object() else {
            builder.error(
                "expected_object",
                "handoff_tasks entries must be objects",
                &ptr,
            );
            continue;
        };
        let (s, oc, ts, br, ev) = (
            required_non_empty_string(obj, "summary", &ptr, builder),
            required_owner_class(obj, &ptr, builder),
            required_non_empty_string(obj, "target_stage", &ptr, builder),
            required_bool(obj, "blocking_review", &ptr, builder),
            required_non_empty_string(obj, "evidence", &ptr, builder),
        );
        if let (
            Some(summary),
            Some(owner_class),
            Some(target_stage),
            Some(blocking_review),
            Some(evidence),
        ) = (s, oc, ts, br, ev)
        {
            tasks.push(HandoffTaskSummary {
                summary,
                owner_class,
                target_stage,
                blocking_review,
                evidence,
                source_pointer: ptr,
            });
        }
    }
    tasks
}

fn required_display_array(
    object: &serde_json::Map<String, Value>,
    field: &str,
    builder: &mut SummaryBuilder,
) -> Vec<String> {
    required_array(object, field, builder)
        .map(|items| items.iter().filter_map(display_safe_value).collect())
        .unwrap_or_default()
}

fn required_non_empty_string(
    object: &serde_json::Map<String, Value>,
    field: &str,
    parent_pointer: &str,
    builder: &mut SummaryBuilder,
) -> Option<String> {
    let ptr = format!("{parent_pointer}/{field}");
    match require_field(object, field, &ptr, builder)? {
        Value::String(v) if !v.trim().is_empty() => Some(v.trim().to_string()),
        Value::String(_) => {
            builder.error(
                "empty_required_string",
                format!("required field {field} must not be empty"),
                ptr,
            );
            None
        }
        _ => {
            builder.error(
                "expected_string",
                format!("required field {field} must be a string"),
                ptr,
            );
            None
        }
    }
}

fn required_owner_class(
    object: &serde_json::Map<String, Value>,
    parent_pointer: &str,
    builder: &mut SummaryBuilder,
) -> Option<HandoffOwnerClass> {
    let ptr = format!("{parent_pointer}/owner_class");
    match require_field(object, "owner_class", &ptr, builder)? {
        Value::String(v) => v
            .parse()
            .map_err(|m| builder.error("invalid_owner_class", m, ptr))
            .ok(),
        _ => {
            builder.error(
                "expected_string",
                "required field owner_class must be a string",
                ptr,
            );
            None
        }
    }
}

fn looks_like_v2(raw_json: &Value) -> bool {
    const KEYS: &[&str] = &[
        "implementation_complete",
        "verification_green",
        "remaining_code_tasks",
        "handoff_tasks",
        "known_risks",
        "tests_run",
        "docs_impacted",
    ];
    raw_json
        .as_object()
        .is_some_and(|obj| KEYS.iter().any(|k| obj.contains_key(*k)))
}

fn display_safe_value(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn is_vague_evidence(value: &str) -> bool {
    let normalized = value.trim().to_ascii_lowercase();
    normalized.len() < 6
        || matches!(
            normalized.as_str(),
            "n/a" | "none" | "todo" | "tbd" | "unknown" | "not sure"
        )
}

fn is_code_writer_owner(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "code_writer" | "code-writer" | "code writer"
    )
}

#[derive(Debug, Default)]
struct SummaryBuilder {
    artifact_path: String,
    status: ImplementationSelfAssessmentStatus,
    implementation_complete: Option<bool>,
    verification_green: Option<bool>,
    remaining_code_tasks: Vec<RemainingCodeTaskSummary>,
    handoff_tasks: Vec<HandoffTaskSummary>,
    known_risks: Vec<String>,
    tests_run: Vec<String>,
    docs_impacted: Vec<String>,
    validation_errors: Vec<ValidationIssue>,
    warnings: Vec<ValidationIssue>,
    raw_artifact_available: bool,
    v1_dimensions_unavailable: bool,
}

impl SummaryBuilder {
    fn new(artifact_path: String, raw_artifact_available: bool) -> Self {
        Self {
            artifact_path,
            raw_artifact_available,
            ..Self::default()
        }
    }

    fn error(&mut self, code: impl Into<String>, msg: impl Into<String>, ptr: impl Into<String>) {
        self.validation_errors.push(ValidationIssue {
            code: code.into(),
            message: msg.into(),
            pointer: ptr.into(),
        });
    }

    fn warn(&mut self, code: impl Into<String>, msg: impl Into<String>, ptr: impl Into<String>) {
        self.warnings.push(ValidationIssue {
            code: code.into(),
            message: msg.into(),
            pointer: ptr.into(),
        });
    }

    fn add_suspicious_classification_warnings(&mut self) {
        if !self.handoff_tasks.is_empty()
            && !self.remaining_code_tasks.is_empty()
            && self.remaining_code_tasks.iter().all(|t| !t.blocking)
        {
            self.warn(
                "suspicious_nonblocking_code_tasks_with_handoff",
                "handoff tasks are present while all remaining code tasks are non-blocking",
                "/remaining_code_tasks",
            );
        }
        if self
            .handoff_tasks
            .iter()
            .filter(|t| t.owner_class == HandoffOwnerClass::Unknown)
            .count()
            > 1
        {
            self.warn(
                "multiple_unknown_owner_class",
                "multiple handoff tasks use owner_class unknown and require human-operator triage",
                "/handoff_tasks",
            );
        }
        let mut vague_ptrs: Vec<_> = self
            .remaining_code_tasks
            .iter()
            .filter(|t| is_vague_evidence(&t.evidence))
            .map(|t| {
                (
                    format!("{}/evidence", t.source_pointer),
                    "remaining code task evidence is too vague for downstream triage",
                )
            })
            .collect();
        vague_ptrs.extend(
            self.handoff_tasks
                .iter()
                .filter(|t| is_vague_evidence(&t.evidence))
                .map(|t| {
                    (
                        format!("{}/evidence", t.source_pointer),
                        "handoff task evidence is too vague for downstream triage",
                    )
                }),
        );
        for (ptr, msg) in vague_ptrs {
            self.warn("vague_evidence", msg, ptr);
        }
    }

    fn derive_status(&mut self) {
        use ImplementationSelfAssessmentStatus as S;
        if !self.validation_errors.is_empty() {
            self.status = S::Invalid;
            return;
        }

        let blocking_code_tasks = self
            .remaining_code_tasks
            .iter()
            .filter(|task| task.blocking)
            .count();
        let has_nonblocking_code_tail =
            !self.remaining_code_tasks.is_empty() && blocking_code_tasks == 0;
        let has_red_nonblocking_code_writer_tail = self.verification_green == Some(false)
            && self
                .remaining_code_tasks
                .iter()
                .any(|task| !task.blocking && is_code_writer_owner(&task.owner));

        self.status = if blocking_code_tasks > 0 || has_red_nonblocking_code_writer_tail {
            S::NeedsCodeFixes
        } else if self.verification_green == Some(false) {
            S::Blocked
        } else if self.verification_green == Some(true)
            && (!self.handoff_tasks.is_empty() || has_nonblocking_code_tail)
        {
            S::HandoffRequired
        } else if self.implementation_complete == Some(true)
            && self.verification_green == Some(true)
            && blocking_code_tasks == 0
        {
            S::Complete
        } else if self.implementation_complete == Some(false) {
            S::NeedsCodeFixes
        } else {
            S::Unknown
        };
    }

    fn finish(self) -> ImplementationSelfAssessmentSummary {
        let mut owner_class_counts = BTreeMap::new();
        let mut target_stage_counts: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        for task in &self.handoff_tasks {
            *owner_class_counts
                .entry(task.owner_class.as_str().to_string())
                .or_insert(0) += 1;
            let stage = target_stage_counts
                .entry(task.target_stage.clone())
                .or_insert((0, 0));
            stage.0 += 1;
            if task.blocking_review {
                stage.1 += 1;
            }
        }

        let target_stage_summaries = target_stage_counts
            .into_iter()
            .map(
                |(target_stage, (count, blocking_review_count))| TargetStageSummary {
                    target_stage,
                    count,
                    blocking_review_count,
                },
            )
            .collect();

        let dimensions_available = !self.v1_dimensions_unavailable;
        let blocking_remaining_code_task_count = dimensions_available.then(|| {
            self.remaining_code_tasks
                .iter()
                .filter(|task| task.blocking)
                .count()
        });
        let blocking_review_handoff_task_count = dimensions_available.then(|| {
            self.handoff_tasks
                .iter()
                .filter(|task| task.blocking_review)
                .count()
        });

        ImplementationSelfAssessmentSummary {
            contract_id: IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.to_string(),
            artifact_path: self.artifact_path,
            status: self.status,
            implementation_complete: self.implementation_complete,
            verification_green: self.verification_green,
            remaining_code_task_count: dimensions_available
                .then_some(self.remaining_code_tasks.len()),
            blocking_remaining_code_task_count,
            handoff_task_count: dimensions_available.then_some(self.handoff_tasks.len()),
            blocking_review_handoff_task_count,
            owner_class_counts,
            target_stage_summaries,
            remaining_code_tasks: self.remaining_code_tasks,
            handoff_tasks: self.handoff_tasks,
            known_risks: self.known_risks,
            tests_run: self.tests_run,
            docs_impacted: self.docs_impacted,
            validation_errors: self.validation_errors,
            warnings: self.warnings,
            raw_artifact_available: self.raw_artifact_available,
        }
    }
}
